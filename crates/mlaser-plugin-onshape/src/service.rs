//! Thread-safe Onshape application service with bounded LRU part-preview cache and a
//! dedicated synchronous OS worker thread (`crossbeam_channel`) for non-blocking GUI integration.

use crate::OnshapeError;
use crate::auth::{OnshapeCredentials, OnshapeSessionInfo};
use crate::client::{
    DocFilter, DocumentDetail, DocumentPage, ElementInfo, OnshapeClient, OnshapeClientBuilder,
    OnshapeResourceRef, PartSummary, VersionInfo, WorkspaceInfo,
};
use crate::dxf_out::{export_profile_r12_dxf, safe_stem};
use crate::geometry::{FaceSelectionMode, extract_profile_with_options};
use crate::materials::MaterialMap;
use crate::preview::{OnshapePartPreview, build_part_preview};
use crossbeam_channel::{Receiver, Sender, unbounded};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

const DEFAULT_PREVIEW_CACHE_CAP: usize = 32;
const DEFAULT_THUMBNAIL_PX: u32 = 160;

/// Requests sent from the GUI thread to the Onshape background worker thread.
#[derive(Debug, Clone)]
pub enum OnshapeWorkerRequest {
    VerifyLogin {
        creds: OnshapeCredentials,
        allow_localhost: bool,
    },
    SignOut,
    ListDocuments {
        filter: DocFilter,
        query: String,
        offset: usize,
        limit: usize,
        append: bool,
    },
    OpenDocument {
        document_id: String,
    },
    ListElements {
        resource: OnshapeResourceRef,
    },
    ListParts {
        resource: OnshapeResourceRef,
    },
    FetchPreview {
        request_id: u64,
        resource: OnshapeResourceRef,
        part: PartSummary,
        face_mode: FaceSelectionMode,
        fetch_thumbnail: bool,
    },
    ExportCleanDxf {
        resource: OnshapeResourceRef,
        part: PartSummary,
        face_mode: FaceSelectionMode,
        out_path: PathBuf,
    },
}

/// Events posted from the Onshape background worker thread back to the GUI thread.
#[derive(Debug, Clone)]
pub enum OnshapeWorkerEvent {
    LoginVerified {
        session: OnshapeSessionInfo,
        creds: OnshapeCredentials,
    },
    LoginFailed {
        message: String,
    },
    SignedOut,
    DocumentsLoaded {
        page: DocumentPage,
        append: bool,
    },
    DocumentOpened {
        detail: DocumentDetail,
        workspaces: Vec<WorkspaceInfo>,
        versions: Vec<VersionInfo>,
    },
    ElementsLoaded {
        resource: OnshapeResourceRef,
        elements: Vec<ElementInfo>,
    },
    PartsLoaded {
        resource: OnshapeResourceRef,
        parts: Vec<PartSummary>,
    },
    PreviewReady {
        request_id: u64,
        preview: Box<OnshapePartPreview>,
    },
    DxfExported {
        path: PathBuf,
        preview: Box<OnshapePartPreview>,
    },
    Error {
        context: String,
        message: String,
    },
}

struct PreviewCache {
    cap: usize,
    entries: VecDeque<(String, OnshapePartPreview)>,
}

impl PreviewCache {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            entries: VecDeque::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<OnshapePartPreview> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let (k, v) = self.entries.remove(pos)?;
        let out = v.clone();
        self.entries.push_back((k, v));
        Some(out)
    }

    fn insert(&mut self, key: String, value: OnshapePartPreview) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        }
        while self.entries.len() >= self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back((key, value));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

struct ServiceInner {
    client: Mutex<Option<OnshapeClient>>,
    cache_dir: Mutex<Option<PathBuf>>,
    material_map: Mutex<MaterialMap>,
    tech_names: Mutex<Vec<String>>,
    previews: Mutex<PreviewCache>,
    latest_preview_req: AtomicU64,
    cancelled: AtomicBool,
}

/// High-level Onshape integration service shared between synchronous callers and the GUI worker.
#[derive(Clone)]
pub struct OnshapeService {
    inner: Arc<ServiceInner>,
}

impl Default for OnshapeService {
    fn default() -> Self {
        Self::new()
    }
}

impl OnshapeService {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ServiceInner {
                client: Mutex::new(None),
                cache_dir: Mutex::new(None),
                material_map: Mutex::new(MaterialMap::new()),
                tech_names: Mutex::new(Vec::new()),
                previews: Mutex::new(PreviewCache::new(DEFAULT_PREVIEW_CACHE_CAP)),
                latest_preview_req: AtomicU64::new(0),
                cancelled: AtomicBool::new(false),
            }),
        }
    }

    pub fn with_client(client: OnshapeClient) -> Self {
        let svc = Self::new();
        *svc.inner.client.lock() = Some(client);
        svc
    }

    pub fn set_cache_dir(&self, dir: Option<PathBuf>) {
        *self.inner.cache_dir.lock() = dir;
    }

    pub fn set_client(&self, client: Option<OnshapeClient>) {
        *self.inner.client.lock() = client;
        self.inner.previews.lock().clear();
    }

    pub fn clear_client(&self) {
        if let Some(c) = self.inner.client.lock().take() {
            c.clear_cache();
        }
        self.inner.previews.lock().clear();
    }

    pub fn has_client(&self) -> bool {
        self.inner.client.lock().is_some()
    }

    pub fn set_material_context(&self, map: MaterialMap, tech_names: Vec<String>) {
        *self.inner.material_map.lock() = map;
        *self.inner.tech_names.lock() = tech_names;
    }

    pub fn clear_preview_cache(&self) {
        self.inner.previews.lock().clear();
    }

    fn require_client(&self) -> Result<OnshapeClient, OnshapeError> {
        self.inner
            .client
            .lock()
            .clone()
            .ok_or_else(|| OnshapeError::NotConnected)
    }

    pub fn connect_and_verify(
        &self,
        creds: OnshapeCredentials,
        allow_localhost: bool,
    ) -> Result<OnshapeSessionInfo, OnshapeError> {
        let mut builder = OnshapeClientBuilder::new(creds)
            .timeout(Duration::from_secs(30))
            .allow_insecure_localhost_for_tests(allow_localhost);
        if let Some(dir) = self.inner.cache_dir.lock().clone() {
            builder = builder.cache_dir(dir);
        }
        let client = builder.build()?;
        let session = client.verify_session()?;
        self.set_client(Some(client));
        Ok(session)
    }

    pub fn verify_session(&self) -> Result<OnshapeSessionInfo, OnshapeError> {
        Ok(self.require_client()?.verify_session()?)
    }

    pub fn list_documents(
        &self,
        filter: DocFilter,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<DocumentPage, OnshapeError> {
        Ok(self
            .require_client()?
            .list_documents(filter, query, offset, limit)?)
    }

    pub fn open_document(
        &self,
        document_id: &str,
    ) -> Result<(DocumentDetail, Vec<WorkspaceInfo>, Vec<VersionInfo>), OnshapeError> {
        let client = self.require_client()?;
        let detail = client.get_document(document_id)?;
        let workspaces = client.list_workspaces(document_id).unwrap_or_default();
        let versions = client.list_versions(document_id).unwrap_or_default();
        Ok((detail, workspaces, versions))
    }

    pub fn list_elements(
        &self,
        res: &OnshapeResourceRef,
    ) -> Result<Vec<ElementInfo>, OnshapeError> {
        Ok(self.require_client()?.list_elements(res)?)
    }

    pub fn list_parts(&self, res: &OnshapeResourceRef) -> Result<Vec<PartSummary>, OnshapeError> {
        Ok(self.require_client()?.list_parts(res)?)
    }

    fn preview_cache_key(
        res: &OnshapeResourceRef,
        part_id: &str,
        face_mode: &FaceSelectionMode,
    ) -> String {
        let mode_s = match face_mode {
            FaceSelectionMode::LargestFace => "largest".to_string(),
            FaceSelectionMode::SideWithFeatures => "features".to_string(),
            FaceSelectionMode::OverrideFaceId(id) => format!("override:{id}"),
        };
        format!("{}|{mode_s}", res.stable_key(part_id))
    }

    pub fn cached_preview(
        &self,
        res: &OnshapeResourceRef,
        part_id: &str,
        face_mode: &FaceSelectionMode,
    ) -> Option<OnshapePartPreview> {
        let key = Self::preview_cache_key(res, part_id, face_mode);
        self.inner.previews.lock().get(&key)
    }

    /// Fetch B-rep body details (plus tessellated edges/mass properties if needed), select the
    /// largest planar face (or requested override), generate & verify clean DXF + `Part`, and
    /// optionally fetch a shaded isometric PNG thumbnail.
    pub fn load_part_preview(
        &self,
        res: &OnshapeResourceRef,
        part: &PartSummary,
        face_mode: &FaceSelectionMode,
        fetch_thumbnail: bool,
    ) -> Result<OnshapePartPreview, OnshapeError> {
        let key = Self::preview_cache_key(res, &part.part_id, face_mode);
        if let Some(hit) = self.inner.previews.lock().get(&key) {
            if !fetch_thumbnail || hit.shaded_png.is_some() {
                return Ok(hit);
            }
        }

        let client = self.require_client()?;
        let body_json = client.fetch_part_bodies(res, &part.part_id)?;
        let mut profile =
            extract_profile_with_options(&body_json, &part.part_id, face_mode, None, None)?;

        if !profile.need_tessellation.is_empty()
            && let Ok(tess) =
                client.fetch_tessellated_edges(res, &part.part_id, &profile.need_tessellation, 0.02)
            && !tess.is_empty()
        {
            profile = extract_profile_with_options(
                &body_json,
                &part.part_id,
                face_mode,
                Some(&tess),
                None,
            )?;
        }

        let volume_m3 = client
            .fetch_mass_properties(res, &part.part_id)
            .ok()
            .flatten();
        if volume_m3.is_some() {
            let tess = if !profile.need_tessellation.is_empty() {
                client
                    .fetch_tessellated_edges(res, &part.part_id, &profile.need_tessellation, 0.02)
                    .ok()
            } else {
                None
            };
            profile = extract_profile_with_options(
                &body_json,
                &part.part_id,
                face_mode,
                tess.as_ref(),
                volume_m3,
            )?;
        }

        let shaded_png = if fetch_thumbnail {
            client
                .fetch_part_thumbnail_png(res, &part.part_id, DEFAULT_THUMBNAIL_PX)
                .ok()
                .flatten()
        } else {
            None
        };

        let mat_map = self.inner.material_map.lock().clone();
        let tech_names = self.inner.tech_names.lock().clone();
        let preview = build_part_preview(
            res.clone(),
            part.clone(),
            profile,
            shaded_png,
            &mat_map,
            &tech_names,
        )?;
        self.inner.previews.lock().insert(key, preview.clone());
        Ok(preview)
    }

    /// Ensure a clean DXF file is exported atomically to `out_path`, returning the preview bundle.
    pub fn export_clean_dxf(
        &self,
        res: &OnshapeResourceRef,
        part: &PartSummary,
        face_mode: &FaceSelectionMode,
        out_path: &Path,
    ) -> Result<OnshapePartPreview, OnshapeError> {
        let preview = self.load_part_preview(res, part, face_mode, false)?;
        export_profile_r12_dxf(&preview.profile, out_path)?;
        Ok(preview)
    }

    /// Compute a collision-free clean DXF output path under `base_dir/<doc>/<part>[_<cfg>].dxf`.
    pub fn suggested_dxf_path(
        base_dir: &Path,
        doc_name: &str,
        res: &OnshapeResourceRef,
        part: &PartSummary,
    ) -> PathBuf {
        let doc_folder = safe_stem(doc_name, "onshape");
        let label = if !part.part_number.trim().is_empty() {
            &part.part_number
        } else if !part.name.trim().is_empty() {
            &part.name
        } else {
            &part.part_id
        };
        let mut stem = safe_stem(label, "part");
        if !res.configuration.is_empty() {
            use sha2::{Digest, Sha256};
            let h = Sha256::digest(res.configuration.as_bytes());
            stem.push('_');
            for b in &h[..3] {
                stem.push_str(&format!("{b:02x}"));
            }
        }
        base_dir.join(doc_folder).join(format!("{stem}.dxf"))
    }

    /// Spawn a dedicated synchronous OS worker thread for non-blocking GUI operation.
    pub fn start_worker(&self) -> OnshapeWorkerHandle {
        let (req_tx, req_rx) = unbounded::<OnshapeWorkerRequest>();
        let (evt_tx, evt_rx) = unbounded::<OnshapeWorkerEvent>();
        let svc = self.clone();
        let handle = std::thread::Builder::new()
            .name("mlaser-onshape-worker".to_string())
            .spawn(move || run_worker_loop(svc, req_rx, evt_tx))
            .expect("spawn onshape worker thread");
        OnshapeWorkerHandle {
            req_tx: Some(req_tx),
            evt_rx,
            service: self.clone(),
            thread: Some(handle),
        }
    }
}

/// Non-blocking handle to the background Onshape worker thread. Cleanly shuts down on `Drop`.
pub struct OnshapeWorkerHandle {
    req_tx: Option<Sender<OnshapeWorkerRequest>>,
    evt_rx: Receiver<OnshapeWorkerEvent>,
    service: OnshapeService,
    thread: Option<JoinHandle<()>>,
}

impl OnshapeWorkerHandle {
    pub fn send(&self, req: OnshapeWorkerRequest) -> bool {
        if let OnshapeWorkerRequest::FetchPreview { request_id, .. } = &req {
            self.service
                .inner
                .latest_preview_req
                .store(*request_id, Ordering::Relaxed);
        }
        self.service.inner.cancelled.store(false, Ordering::Relaxed);
        self.req_tx.as_ref().is_some_and(|tx| tx.send(req).is_ok())
    }

    pub fn poll_events(&self) -> Vec<OnshapeWorkerEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.evt_rx.try_recv() {
            out.push(evt);
        }
        out
    }

    pub fn cancel_inflight(&self) {
        self.service.inner.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn service(&self) -> &OnshapeService {
        &self.service
    }
}

impl Drop for OnshapeWorkerHandle {
    fn drop(&mut self) {
        self.service.inner.cancelled.store(true, Ordering::Relaxed);
        self.req_tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run_worker_loop(
    svc: OnshapeService,
    req_rx: Receiver<OnshapeWorkerRequest>,
    evt_tx: Sender<OnshapeWorkerEvent>,
) {
    while let Ok(req) = req_rx.recv() {
        let evt = match req {
            OnshapeWorkerRequest::VerifyLogin {
                creds,
                allow_localhost,
            } => match svc.connect_and_verify(creds.clone(), allow_localhost) {
                Ok(session) => OnshapeWorkerEvent::LoginVerified { session, creds },
                Err(e) => OnshapeWorkerEvent::LoginFailed {
                    message: e.to_string(),
                },
            },
            OnshapeWorkerRequest::SignOut => {
                svc.clear_client();
                OnshapeWorkerEvent::SignedOut
            }
            OnshapeWorkerRequest::ListDocuments {
                filter,
                query,
                offset,
                limit,
                append,
            } => match svc.list_documents(filter, &query, offset, limit) {
                Ok(page) => OnshapeWorkerEvent::DocumentsLoaded { page, append },
                Err(e) => OnshapeWorkerEvent::Error {
                    context: "List documents".to_string(),
                    message: e.to_string(),
                },
            },
            OnshapeWorkerRequest::OpenDocument { document_id } => {
                match svc.open_document(&document_id) {
                    Ok((detail, workspaces, versions)) => OnshapeWorkerEvent::DocumentOpened {
                        detail,
                        workspaces,
                        versions,
                    },
                    Err(e) => OnshapeWorkerEvent::Error {
                        context: "Open document".to_string(),
                        message: e.to_string(),
                    },
                }
            }
            OnshapeWorkerRequest::ListElements { resource } => match svc.list_elements(&resource) {
                Ok(elements) => OnshapeWorkerEvent::ElementsLoaded { resource, elements },
                Err(e) => OnshapeWorkerEvent::Error {
                    context: "List elements".to_string(),
                    message: e.to_string(),
                },
            },
            OnshapeWorkerRequest::ListParts { resource } => match svc.list_parts(&resource) {
                Ok(parts) => OnshapeWorkerEvent::PartsLoaded { resource, parts },
                Err(e) => OnshapeWorkerEvent::Error {
                    context: "List parts".to_string(),
                    message: e.to_string(),
                },
            },
            OnshapeWorkerRequest::FetchPreview {
                request_id,
                resource,
                part,
                face_mode,
                fetch_thumbnail,
            } => {
                // Skip stale preview requests when the user rapidly clicks through parts.
                if svc.inner.cancelled.load(Ordering::Relaxed)
                    || svc.inner.latest_preview_req.load(Ordering::Relaxed) > request_id
                {
                    continue;
                }
                match svc.load_part_preview(&resource, &part, &face_mode, fetch_thumbnail) {
                    Ok(preview) => OnshapeWorkerEvent::PreviewReady {
                        request_id,
                        preview: Box::new(preview),
                    },
                    Err(e) => OnshapeWorkerEvent::Error {
                        context: format!("Preview {}", part.name),
                        message: e.to_string(),
                    },
                }
            }
            OnshapeWorkerRequest::ExportCleanDxf {
                resource,
                part,
                face_mode,
                out_path,
            } => match svc.export_clean_dxf(&resource, &part, &face_mode, &out_path) {
                Ok(preview) => OnshapeWorkerEvent::DxfExported {
                    path: out_path,
                    preview: Box::new(preview),
                },
                Err(e) => OnshapeWorkerEvent::Error {
                    context: format!("Export DXF {}", part.name),
                    message: e.to_string(),
                },
            },
        };
        if evt_tx.send(evt).is_err() {
            break;
        }
    }
}
