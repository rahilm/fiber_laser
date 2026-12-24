//! Pure-Rust native OS file dialogs (macOS `NSOpenPanel`/`NSSavePanel`, Windows Win32 dialogs,
//! and built-in `egui` [`FileBrowserModal`] fallback) with headless test queue priority.

use egui::{Align, CornerRadius, Layout, RichText, vec2};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Extension filter presented to native OS dialogs and the built-in `egui` file browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileFilter {
    pub name: String,
    pub extensions: Vec<String>,
}

impl FileFilter {
    pub fn new(name: impl Into<String>, exts: &[&str]) -> Self {
        let extensions = exts
            .iter()
            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        Self {
            name: name.into(),
            extensions,
        }
    }

    /// Returns `true` when `path` passes this filter (empty or `"*"` accepts everything).
    pub fn matches(&self, path: &Path) -> bool {
        if self.extensions.is_empty() || self.extensions.iter().any(|e| e == "*") {
            return true;
        }
        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            return false;
        };
        let lower = ext.to_ascii_lowercase();
        self.extensions.iter().any(|e| e == &lower)
    }

    /// First concrete non-wildcard extension for default save suffixes.
    pub fn first_concrete_ext(&self) -> Option<&str> {
        self.extensions
            .iter()
            .map(String::as_str)
            .find(|e| *e != "*" && !e.is_empty())
    }
}

/// File picker mode supported across macOS, Windows, and `FileBrowserModal`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum FileDialogMode {
    #[default]
    OpenSingle,
    OpenMultiple,
    Save {
        default_name: String,
    },
    PickFolder,
}

#[derive(Debug, Clone)]
struct DirEntryRow {
    path: PathBuf,
    name: String,
    is_dir: bool,
    size_bytes: u64,
}

/// Pure-`egui` non-blocking file browser modal used on Linux and as a fallback when native OS
/// panels are unavailable.
#[derive(Debug, Clone)]
pub struct FileBrowserModal {
    pub open: bool,
    pub tag: String,
    pub title: String,
    pub mode: FileDialogMode,
    pub current_dir: PathBuf,
    pub filters: Vec<FileFilter>,
    pub active_filter_idx: usize,
    pub filename_input: String,
    pub selected_paths: Vec<PathBuf>,
    pub show_hidden: bool,
    pub error_text: Option<String>,
    entries: Vec<DirEntryRow>,
    entries_dirty: bool,
    cached_dir: PathBuf,
    cached_filter_idx: usize,
    cached_show_hidden: bool,
}

impl Default for FileBrowserModal {
    fn default() -> Self {
        Self {
            open: false,
            tag: String::new(),
            title: "Select File".to_string(),
            mode: FileDialogMode::OpenSingle,
            current_dir: default_initial_dir(None),
            filters: Vec::new(),
            active_filter_idx: 0,
            filename_input: String::new(),
            selected_paths: Vec::new(),
            show_hidden: false,
            error_text: None,
            entries: Vec::new(),
            entries_dirty: true,
            cached_dir: PathBuf::new(),
            cached_filter_idx: usize::MAX,
            cached_show_hidden: false,
        }
    }
}

impl FileBrowserModal {
    pub fn open_dialog(
        &mut self,
        title: &str,
        mode: FileDialogMode,
        filters: &[FileFilter],
        tag: &str,
        initial_dir: Option<&Path>,
    ) {
        self.open = true;
        self.title = title.to_string();
        self.tag = tag.to_string();
        self.filters = filters.to_vec();
        self.active_filter_idx = 0;
        self.filename_input = match &mode {
            FileDialogMode::Save { default_name } => default_name.clone(),
            _ => String::new(),
        };
        self.mode = mode;
        self.current_dir = default_initial_dir(initial_dir);
        self.selected_paths.clear();
        self.error_text = None;
        self.entries_dirty = true;
    }

    pub fn navigate_to(&mut self, dir: PathBuf) {
        if dir.is_dir() {
            self.current_dir = dir;
            self.selected_paths.clear();
            self.error_text = None;
            self.entries_dirty = true;
        }
    }

    fn refresh_entries_if_needed(&mut self) {
        if !self.entries_dirty
            && self.cached_dir == self.current_dir
            && self.cached_filter_idx == self.active_filter_idx
            && self.cached_show_hidden == self.show_hidden
        {
            return;
        }
        self.entries.clear();
        self.error_text = None;

        let active_filter = self.filters.get(self.active_filter_idx);
        let pick_folder = matches!(self.mode, FileDialogMode::PickFolder);

        match std::fs::read_dir(&self.current_dir) {
            Ok(rd) => {
                for entry in rd.flatten() {
                    let path = entry.path();
                    let name = entry.file_name().to_string_lossy().to_string();
                    if !self.show_hidden && name.starts_with('.') {
                        continue;
                    }
                    let meta = match entry.metadata() {
                        Ok(m) => m,
                        Err(_) => continue,
                    };
                    let is_dir = meta.is_dir();
                    if !is_dir {
                        if pick_folder {
                            continue;
                        }
                        if let Some(filter) = active_filter
                            && !filter.matches(&path)
                        {
                            continue;
                        }
                    }
                    self.entries.push(DirEntryRow {
                        path,
                        name,
                        is_dir,
                        size_bytes: if is_dir { 0 } else { meta.len() },
                    });
                }
                self.entries.sort_by(|a, b| {
                    (!a.is_dir)
                        .cmp(&(!b.is_dir))
                        .then_with(|| {
                            a.name
                                .to_ascii_lowercase()
                                .cmp(&b.name.to_ascii_lowercase())
                        })
                        .then_with(|| a.name.cmp(&b.name))
                });
            }
            Err(e) => {
                self.error_text = Some(format!("Cannot read directory: {e}"));
            }
        }

        self.cached_dir = self.current_dir.clone();
        self.cached_filter_idx = self.active_filter_idx;
        self.cached_show_hidden = self.show_hidden;
        self.entries_dirty = false;
    }

    fn resolve_save_path(&self) -> Option<PathBuf> {
        let raw = self.filename_input.trim();
        if raw.is_empty() {
            return None;
        }
        let mut p = PathBuf::from(raw);
        if !p.is_absolute() {
            p = self.current_dir.join(p);
        }
        if p.extension().is_none()
            && let Some(filter) = self.filters.get(self.active_filter_idx)
            && let Some(ext) = filter.first_concrete_ext()
        {
            p.set_extension(ext);
        }
        Some(p)
    }

    /// Render the file browser modal. Returns `Some((tag, selected_paths))` upon confirmation.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<(String, Vec<PathBuf>)> {
        if !self.open {
            return None;
        }
        self.refresh_entries_if_needed();

        let mut confirmed: Option<Vec<PathBuf>> = None;
        let mut close_now = false;
        let mut nav_target: Option<PathBuf> = None;

        let window_title = self.title.clone();
        let quick_roots = quick_root_dirs();
        let is_multi = matches!(self.mode, FileDialogMode::OpenMultiple);
        let is_save = matches!(self.mode, FileDialogMode::Save { .. });
        let is_folder = matches!(self.mode, FileDialogMode::PickFolder);

        let screen = ctx.content_rect().size();
        let max_sz = vec2((screen.x - 40.0).max(320.0), (screen.y - 40.0).max(240.0));
        let min_sz = vec2(520.0_f32.min(max_sz.x), 360.0_f32.min(max_sz.y));
        let def_sz = vec2(680.0_f32.min(max_sz.x), 460.0_f32.min(max_sz.y));

        egui::Window::new(window_title)
            .id(egui::Id::unique("rslaser_file_browser_modal"))
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(def_sz)
            .min_size(min_sz)
            .max_size(max_sz)
            .show(ctx, |ui| {
                // Quick roots + Up button + hidden toggle
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            self.current_dir.parent().is_some(),
                            egui::Button::new("Up .."),
                        )
                        .on_disabled_hover_text("Already at filesystem root")
                        .clicked()
                        && let Some(parent) = self.current_dir.parent()
                    {
                        nav_target = Some(parent.to_path_buf());
                    }
                    ui.separator();
                    for (label, dir) in &quick_roots {
                        let active = self.current_dir == *dir;
                        if ui.selectable_label(active, label).clicked() {
                            nav_target = Some(dir.clone());
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.checkbox(&mut self.show_hidden, "Hidden").changed() {
                            self.entries_dirty = true;
                        }
                    });
                });

                // Breadcrumbs
                let mut crumbs: Vec<(String, PathBuf)> = Vec::new();
                let mut acc = PathBuf::new();
                for comp in self.current_dir.components() {
                    acc.push(comp.as_os_str());
                    let label = match comp {
                        std::path::Component::RootDir => "/".to_string(),
                        other => other.as_os_str().to_string_lossy().to_string(),
                    };
                    crumbs.push((label, acc.clone()));
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
                    for (idx, (label, path)) in crumbs.iter().enumerate() {
                        if idx > 0 && label != "/" {
                            ui.label(RichText::new("/").weak());
                        }
                        if ui.small_button(label).clicked() {
                            nav_target = Some(path.clone());
                        }
                    }
                });

                ui.separator();

                if let Some(ref err) = self.error_text {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }

                // Entries list
                let footer_reserve = if is_save { 108.0 } else { 96.0 };
                let list_max_h = (ui.available_height() - footer_reserve).clamp(160.0, 420.0);
                egui::Frame::new()
                    .fill(ui.visuals().extreme_bg_color)
                    .corner_radius(CornerRadius::same(4))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("file_browser_entries")
                            .auto_shrink([false, false])
                            .max_height(list_max_h)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                if self.entries.is_empty() {
                                    ui.label(RichText::new("No matching entries.").weak());
                                }
                                let rows = self.entries.clone();
                                for row in rows {
                                    let is_selected = self.selected_paths.contains(&row.path);
                                    let row_w = ui.available_width();
                                    let size_w = if row.is_dir { 0.0 } else { 70.0 };
                                    let check_w = if is_multi && !row.is_dir { 26.0 } else { 0.0 };
                                    let name_max_w = (row_w - size_w - check_w - 8.0).max(80.0);
                                    ui.horizontal(|ui| {
                                        if is_multi && !row.is_dir {
                                            let mut checked = is_selected;
                                            if ui.checkbox(&mut checked, "").changed() {
                                                if checked {
                                                    if !self.selected_paths.contains(&row.path) {
                                                        self.selected_paths.push(row.path.clone());
                                                    }
                                                } else {
                                                    self.selected_paths.retain(|p| p != &row.path);
                                                }
                                            }
                                        }
                                        let prefix = if row.is_dir { "[Dir] " } else { "" };
                                        let display_name = format!("{prefix}{}", row.name);
                                        let resp = ui
                                            .allocate_ui_with_layout(
                                                vec2(name_max_w, 22.0),
                                                Layout::left_to_right(Align::Center),
                                                |ui| {
                                                    ui.set_max_width(name_max_w);
                                                    ui.add(
                                                        egui::Button::selectable(
                                                            is_selected,
                                                            display_name,
                                                        )
                                                        .truncate(),
                                                    )
                                                },
                                            )
                                            .inner;
                                        if resp.clicked() {
                                            if row.is_dir {
                                                if is_folder {
                                                    self.selected_paths = vec![row.path.clone()];
                                                }
                                            } else if is_multi {
                                                if is_selected {
                                                    self.selected_paths.retain(|p| p != &row.path);
                                                } else {
                                                    self.selected_paths.push(row.path.clone());
                                                }
                                            } else {
                                                self.selected_paths = vec![row.path.clone()];
                                                if is_save {
                                                    self.filename_input = row.name.clone();
                                                }
                                            }
                                        }
                                        if resp.double_clicked() {
                                            if row.is_dir {
                                                nav_target = Some(row.path.clone());
                                            } else if !is_folder {
                                                if is_save {
                                                    self.filename_input = row.name.clone();
                                                    if let Some(p) = self.resolve_save_path() {
                                                        confirmed = Some(vec![p]);
                                                        close_now = true;
                                                    }
                                                } else {
                                                    confirmed = Some(vec![row.path.clone()]);
                                                    close_now = true;
                                                }
                                            }
                                        }
                                        if !row.is_dir {
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        RichText::new(format_size(row.size_bytes))
                                                            .small()
                                                            .weak(),
                                                    );
                                                },
                                            );
                                        }
                                    });
                                }
                            });
                    });

                ui.separator();

                if is_save {
                    ui.horizontal(|ui| {
                        ui.label("Filename:");
                        let edit = ui.add(
                            egui::TextEdit::singleline(&mut self.filename_input)
                                .desired_width(f32::INFINITY),
                        );
                        if edit.lost_focus()
                            && ui.input(|i| i.key_pressed(egui::Key::Enter))
                            && let Some(p) = self.resolve_save_path()
                        {
                            confirmed = Some(vec![p]);
                            close_now = true;
                        }
                    });
                }

                ui.horizontal(|ui| {
                    if !is_folder && !self.filters.is_empty() {
                        let cur_label = self
                            .filters
                            .get(self.active_filter_idx)
                            .map(|f| filter_display_label(f))
                            .unwrap_or_else(|| "All files".to_string());
                        egui::ComboBox::from_id_salt("file_browser_filter")
                            .selected_text(cur_label)
                            .show_ui(ui, |ui| {
                                for (idx, f) in self.filters.iter().enumerate() {
                                    if ui
                                        .selectable_value(
                                            &mut self.active_filter_idx,
                                            idx,
                                            filter_display_label(f),
                                        )
                                        .changed()
                                    {
                                        self.entries_dirty = true;
                                    }
                                }
                            });
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_confirm = if is_save {
                            !self.filename_input.trim().is_empty()
                        } else if is_folder {
                            true
                        } else {
                            !self.selected_paths.is_empty()
                        };
                        let confirm_lbl = if is_save {
                            "Save"
                        } else if is_folder {
                            "Select Folder"
                        } else {
                            "Open"
                        };
                        let confirm_btn = egui::Button::new(confirm_lbl).min_size(vec2(84.0, 28.0));
                        if ui
                            .add_enabled(can_confirm, confirm_btn)
                            .on_disabled_hover_text(if is_save {
                                "Enter a file name first"
                            } else {
                                "Select a file or folder first"
                            })
                            .clicked()
                        {
                            if is_save {
                                if let Some(p) = self.resolve_save_path() {
                                    confirmed = Some(vec![p]);
                                    close_now = true;
                                }
                            } else if is_folder {
                                let chosen = self
                                    .selected_paths
                                    .first()
                                    .cloned()
                                    .unwrap_or_else(|| self.current_dir.clone());
                                confirmed = Some(vec![chosen]);
                                close_now = true;
                            } else {
                                confirmed = Some(self.selected_paths.clone());
                                close_now = true;
                            }
                        }
                        if ui
                            .add(egui::Button::new("Cancel").min_size(vec2(76.0, 28.0)))
                            .clicked()
                        {
                            close_now = true;
                        }
                    });
                });
            });

        if let Some(dir) = nav_target {
            self.navigate_to(dir);
        }
        if close_now {
            self.open = false;
        }
        confirmed.map(|paths| (self.tag.clone(), paths))
    }
}

/// Coordinates headless test queues, native macOS/Windows dialogs, and the `egui` fallback modal.
#[derive(Debug, Clone, Default)]
pub struct FileDialogController {
    pub last_dir: Option<PathBuf>,
    pub modal: FileBrowserModal,
    pub pending_tag: Option<String>,
}

impl FileDialogController {
    pub fn is_modal_open(&self) -> bool {
        self.modal.open
    }

    pub fn show_modal(&mut self, ctx: &egui::Context) -> Option<(String, Vec<PathBuf>)> {
        let result = self.modal.show(ctx);
        if let Some((_, ref paths)) = result {
            self.record_last_dir(paths, matches!(self.modal.mode, FileDialogMode::PickFolder));
            self.pending_tag = None;
        } else if !self.modal.open {
            self.pending_tag = None;
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resolve_or_open(
        &mut self,
        queue: &mut VecDeque<PathBuf>,
        allow_native_os: bool,
        allow_egui_fallback: bool,
        title: &str,
        mode: FileDialogMode,
        filters: &[FileFilter],
        tag: &str,
    ) -> Option<Vec<PathBuf>> {
        // 1. Headless test queue always has highest priority.
        if !queue.is_empty() {
            let paths = match mode {
                FileDialogMode::OpenMultiple => queue.drain(..).collect::<Vec<_>>(),
                FileDialogMode::OpenSingle
                | FileDialogMode::Save { .. }
                | FileDialogMode::PickFolder => {
                    vec![queue.pop_front().expect("checked non-empty")]
                }
            };
            self.record_last_dir(&paths, matches!(mode, FileDialogMode::PickFolder));
            return Some(paths);
        }

        // 2. Native OS dialogs (macOS AppKit / Windows Win32; Linux uses built-in egui browser).
        if allow_native_os {
            #[cfg(target_os = "macos")]
            {
                match macos_native_panel(title, &mode, filters, self.last_dir.as_deref()) {
                    Ok(Some(paths)) => {
                        self.record_last_dir(&paths, matches!(mode, FileDialogMode::PickFolder));
                        return Some(paths);
                    }
                    Ok(None) => return None,
                    Err(()) => {
                        if allow_egui_fallback {
                            self.open_egui_modal(title, mode, filters, tag);
                        }
                        return None;
                    }
                }
            }
            #[cfg(target_os = "windows")]
            {
                let picked = windows_native_dialog(title, &mode, filters, self.last_dir.as_deref());
                if let Some(ref paths) = picked {
                    self.record_last_dir(paths, matches!(mode, FileDialogMode::PickFolder));
                }
                return picked;
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                self.open_egui_modal(title, mode, filters, tag);
                return None;
            }
        }

        // 3. Explicit pure-egui fallback modal.
        if allow_egui_fallback {
            self.open_egui_modal(title, mode, filters, tag);
        }
        None
    }

    fn open_egui_modal(
        &mut self,
        title: &str,
        mode: FileDialogMode,
        filters: &[FileFilter],
        tag: &str,
    ) {
        self.pending_tag = Some(tag.to_string());
        self.modal
            .open_dialog(title, mode, filters, tag, self.last_dir.as_deref());
    }

    fn record_last_dir(&mut self, paths: &[PathBuf], is_folder: bool) {
        let Some(first) = paths.first() else {
            return;
        };
        let candidate = if is_folder || first.is_dir() {
            Some(first.to_path_buf())
        } else {
            first.parent().map(Path::to_path_buf)
        };
        if let Some(dir) = candidate
            && !dir.as_os_str().is_empty()
        {
            self.last_dir = Some(dir);
        }
    }
}

fn filter_display_label(f: &FileFilter) -> String {
    if f.extensions.is_empty() || f.extensions.iter().any(|e| e == "*") {
        format!("{} (*.*)", f.name)
    } else {
        let pat = f
            .extensions
            .iter()
            .map(|e| format!("*.{e}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{} ({pat})", f.name)
    }
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", (bytes as f64) / 1024.0)
    } else {
        format!("{:.1} MB", (bytes as f64) / (1024.0 * 1024.0))
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

fn default_initial_dir(initial_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = initial_dir
        && dir.is_dir()
    {
        return dir.to_path_buf();
    }
    if let Ok(cwd) = std::env::current_dir()
        && cwd.is_dir()
    {
        return cwd;
    }
    home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

fn quick_root_dirs() -> Vec<(String, PathBuf)> {
    let mut roots = Vec::new();
    if let Some(home) = home_dir() {
        roots.push(("Home".to_string(), home.clone()));
        let docs = home.join("Documents");
        if docs.is_dir() {
            roots.push(("Documents".to_string(), docs));
        }
        let desk = home.join("Desktop");
        if desk.is_dir() {
            roots.push(("Desktop".to_string(), desk));
        }
    }
    if let Ok(cwd) = std::env::current_dir()
        && cwd.is_dir()
        && !roots.iter().any(|(_, p)| p == &cwd)
    {
        roots.push(("Workspace".to_string(), cwd));
    }
    roots
}

// -------------------------------------------------------------------------
// macOS AppKit NSOpenPanel / NSSavePanel backend
// -------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn macos_native_panel(
    title: &str,
    mode: &FileDialogMode,
    filters: &[FileFilter],
    initial_dir: Option<&Path>,
) -> Result<Option<Vec<PathBuf>>, ()> {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSApplication, NSModalResponseOK, NSOpenPanel, NSSavePanel};
    use objc2_foundation::{NSArray, NSString, NSURL};

    let Some(mtm) = MainThreadMarker::new() else {
        return Err(());
    };

    // Ensure the modal panel is brought to the front cleanly.
    let ns_app = NSApplication::sharedApplication(mtm);
    #[allow(deprecated)]
    ns_app.activateIgnoringOtherApps(true);

    let first_allows_all = filters.is_empty()
        || filters
            .first()
            .is_some_and(|f| f.extensions.is_empty() || f.extensions.iter().any(|e| e == "*"));
    let has_any_wildcard = filters
        .iter()
        .any(|f| f.extensions.is_empty() || f.extensions.iter().any(|e| e == "*"));
    let allowed_exts: Vec<Retained<NSString>> = filters
        .iter()
        .flat_map(|f| f.extensions.iter())
        .filter(|e| *e != "*" && !e.is_empty())
        .map(|e| NSString::from_str(e))
        .collect();
    let title_ns = NSString::from_str(title);
    let dir_url = initial_dir
        .filter(|p| p.is_dir())
        .and_then(|p| p.to_str())
        .map(|s| NSURL::fileURLWithPath_isDirectory(&NSString::from_str(s), true));

    match mode {
        FileDialogMode::Save { default_name } => {
            let panel = NSSavePanel::savePanel(mtm);
            panel.setTitle(Some(&title_ns));
            if !default_name.is_empty() {
                panel.setNameFieldStringValue(&NSString::from_str(default_name));
            }
            if let Some(ref url) = dir_url {
                panel.setDirectoryURL(Some(url));
            }
            if !first_allows_all && !allowed_exts.is_empty() {
                let arr = NSArray::from_retained_slice(&allowed_exts);
                #[allow(deprecated)]
                panel.setAllowedFileTypes(Some(&arr));
                if has_any_wildcard {
                    panel.setAllowsOtherFileTypes(true);
                }
            } else {
                panel.setAllowsOtherFileTypes(true);
            }
            if panel.runModal() == NSModalResponseOK
                && let Some(url) = panel.URL()
                && let Some(path_ns) = url.path()
            {
                return Ok(Some(vec![PathBuf::from(path_ns.to_string())]));
            }
            Ok(None)
        }
        FileDialogMode::OpenSingle | FileDialogMode::OpenMultiple | FileDialogMode::PickFolder => {
            let panel = NSOpenPanel::openPanel(mtm);
            let is_folder = matches!(mode, FileDialogMode::PickFolder);
            let is_multi = matches!(mode, FileDialogMode::OpenMultiple);
            panel.setTitle(Some(&title_ns));
            panel.setCanChooseFiles(!is_folder);
            panel.setCanChooseDirectories(is_folder);
            panel.setAllowsMultipleSelection(is_multi);
            if let Some(ref url) = dir_url {
                panel.setDirectoryURL(Some(url));
            }
            // Note: `setAllowsOtherFileTypes` is ignored by NSOpenPanel, so omit
            // `setAllowedFileTypes` whenever filters are empty or include a wildcard filter.
            if !is_folder && !first_allows_all && !has_any_wildcard && !allowed_exts.is_empty() {
                let arr = NSArray::from_retained_slice(&allowed_exts);
                #[allow(deprecated)]
                panel.setAllowedFileTypes(Some(&arr));
            }
            if panel.runModal() == NSModalResponseOK {
                let urls = panel.URLs();
                let mut out = Vec::new();
                for url in urls.to_vec() {
                    if let Some(path_ns) = url.path() {
                        out.push(PathBuf::from(path_ns.to_string()));
                    }
                }
                if !out.is_empty() {
                    return Ok(Some(out));
                }
            }
            Ok(None)
        }
    }
}

// -------------------------------------------------------------------------
// Windows Win32 GetOpenFileNameW / GetSaveFileNameW / SHBrowseForFolderW
// -------------------------------------------------------------------------

#[cfg(target_os = "windows")]
fn windows_native_dialog(
    title: &str,
    mode: &FileDialogMode,
    filters: &[FileFilter],
    initial_dir: Option<&Path>,
) -> Option<Vec<PathBuf>> {
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, GetSaveFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
        OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    use windows_sys::Win32::UI::Shell::{
        BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW, SHBrowseForFolderW,
        SHGetPathFromIDListW,
    };

    fn to_wide_null(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    fn build_win32_filter(filters: &[FileFilter]) -> Vec<u16> {
        let mut out = Vec::new();
        let mut has_wildcard = false;
        for f in filters {
            let exts: Vec<&str> = f
                .extensions
                .iter()
                .map(String::as_str)
                .filter(|e| !e.is_empty())
                .collect();
            let pattern = if exts.is_empty() || exts.contains(&"*") {
                has_wildcard = true;
                "*.*".to_string()
            } else {
                exts.iter()
                    .map(|e| format!("*.{e}"))
                    .collect::<Vec<_>>()
                    .join(";")
            };
            let label = format!("{} ({pattern})", f.name);
            out.extend(label.encode_utf16());
            out.push(0);
            out.extend(pattern.encode_utf16());
            out.push(0);
        }
        if !has_wildcard {
            out.extend("All files (*.*)".encode_utf16());
            out.push(0);
            out.extend("*.*".encode_utf16());
            out.push(0);
        }
        out.push(0);
        out
    }

    fn parse_win32_file_buffer(buf: &[u16], multi: bool) -> Vec<PathBuf> {
        let mut parts: Vec<OsString> = Vec::new();
        let mut start = 0usize;
        while start < buf.len() {
            let rel_end = buf[start..].iter().position(|&c| c == 0).unwrap_or(0);
            if rel_end == 0 {
                break;
            }
            parts.push(OsString::from_wide(&buf[start..start + rel_end]));
            start += rel_end + 1;
            if !multi {
                break;
            }
        }
        if parts.is_empty() {
            return Vec::new();
        }
        if multi && parts.len() >= 2 {
            let dir = PathBuf::from(&parts[0]);
            parts[1..].iter().map(|name| dir.join(name)).collect()
        } else {
            vec![PathBuf::from(&parts[0])]
        }
    }

    let title_w = to_wide_null(OsStr::new(title));
    let init_dir_w = initial_dir
        .filter(|p| p.is_dir())
        .map(|p| to_wide_null(p.as_os_str()));

    match mode {
        FileDialogMode::PickFolder => {
            let mut bi = BROWSEINFOW::default();
            bi.lpszTitle = title_w.as_ptr();
            bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
            let pidl = unsafe { SHBrowseForFolderW(&bi) };
            if pidl.is_null() {
                return None;
            }
            let mut buf = vec![0u16; 260];
            let ok = unsafe { SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) };
            unsafe {
                CoTaskMemFree(pidl.cast());
            }
            if ok != 0 {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                if len > 0 {
                    return Some(vec![PathBuf::from(OsString::from_wide(&buf[..len]))]);
                }
            }
            None
        }
        FileDialogMode::Save { default_name } => {
            let filter_w = build_win32_filter(filters);
            let def_ext_w = filters
                .first()
                .and_then(|f| f.first_concrete_ext())
                .map(|e| to_wide_null(OsStr::new(e)));
            let mut file_buf = vec![0u16; 32_768];
            let initial_name: Vec<u16> = default_name.encode_utf16().collect();
            let copy_len = initial_name.len().min(file_buf.len() - 1);
            file_buf[..copy_len].copy_from_slice(&initial_name[..copy_len]);

            let mut ofn = OPENFILENAMEW::default();
            ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
            ofn.lpstrFilter = filter_w.as_ptr();
            ofn.lpstrFile = file_buf.as_mut_ptr();
            ofn.nMaxFile = file_buf.len() as u32;
            ofn.lpstrTitle = title_w.as_ptr();
            ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
            if let Some(ref d) = init_dir_w {
                ofn.lpstrInitialDir = d.as_ptr();
            }
            if let Some(ref ext) = def_ext_w {
                ofn.lpstrDefExt = ext.as_ptr();
            }
            if unsafe { GetSaveFileNameW(&mut ofn) } != 0 {
                let paths = parse_win32_file_buffer(&file_buf, false);
                if !paths.is_empty() {
                    return Some(paths);
                }
            }
            None
        }
        FileDialogMode::OpenSingle | FileDialogMode::OpenMultiple => {
            let multi = matches!(mode, FileDialogMode::OpenMultiple);
            let filter_w = build_win32_filter(filters);
            let mut file_buf = vec![0u16; 32_768];

            let mut ofn = OPENFILENAMEW::default();
            ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
            ofn.lpstrFilter = filter_w.as_ptr();
            ofn.lpstrFile = file_buf.as_mut_ptr();
            ofn.nMaxFile = file_buf.len() as u32;
            ofn.lpstrTitle = title_w.as_ptr();
            ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
            if multi {
                ofn.Flags |= OFN_ALLOWMULTISELECT;
            }
            if let Some(ref d) = init_dir_w {
                ofn.lpstrInitialDir = d.as_ptr();
            }
            if unsafe { GetOpenFileNameW(&mut ofn) } != 0 {
                let paths = parse_win32_file_buffer(&file_buf, multi);
                if !paths.is_empty() {
                    return Some(paths);
                }
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_filter_matches_case_insensitively_and_normalizes_dots() {
        let dxf = FileFilter::new("CAD drawings", &[".DXF", "svg"]);
        assert!(dxf.matches(Path::new("part.dxf")));
        assert!(dxf.matches(Path::new("PART.SVG")));
        assert!(!dxf.matches(Path::new("notes.txt")));
        assert_eq!(dxf.first_concrete_ext(), Some("dxf"));

        let any = FileFilter::new("All files", &["*"]);
        assert!(any.matches(Path::new("anything")));
        assert_eq!(any.first_concrete_ext(), None);
    }

    #[test]
    fn resolve_or_open_prioritizes_test_queue_and_tracks_last_dir() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.rsz");
        let b = dir.path().join("b.rsz");
        let mut queue = VecDeque::from([a.clone(), b.clone()]);
        let mut ctrl = FileDialogController::default();

        let first = ctrl.resolve_or_open(
            &mut queue,
            true,
            true,
            "Open",
            FileDialogMode::OpenSingle,
            &[],
            "file.open",
        );
        assert_eq!(first, Some(vec![a]));
        assert_eq!(queue.len(), 1);
        assert_eq!(ctrl.last_dir.as_deref(), Some(dir.path()));

        queue.push_back(dir.path().join("c.rsz"));
        let all = ctrl.resolve_or_open(
            &mut queue,
            true,
            true,
            "Import",
            FileDialogMode::OpenMultiple,
            &[],
            "file.import",
        );
        assert_eq!(all.as_ref().map(Vec::len), Some(2));
        assert!(queue.is_empty());
    }

    #[test]
    fn empty_queue_opens_egui_fallback_modal_and_filters_entries() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("subdir");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(dir.path().join("cut.dxf"), b"dxf").unwrap();
        std::fs::write(dir.path().join("readme.txt"), b"txt").unwrap();

        let mut queue = VecDeque::new();
        let mut ctrl = FileDialogController {
            last_dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };

        // Both flags false -> stays closed.
        let res = ctrl.resolve_or_open(
            &mut queue,
            false,
            false,
            "Open DXF",
            FileDialogMode::OpenSingle,
            &[FileFilter::new("DXF", &["dxf"])],
            "file.import",
        );
        assert!(res.is_none());
        assert!(!ctrl.is_modal_open());

        // Fallback true -> opens modal with tag and filtered directory listing.
        let res = ctrl.resolve_or_open(
            &mut queue,
            false,
            true,
            "Open DXF",
            FileDialogMode::OpenSingle,
            &[FileFilter::new("DXF", &["dxf"])],
            "file.import",
        );
        assert!(res.is_none());
        assert!(ctrl.is_modal_open());
        assert_eq!(ctrl.pending_tag.as_deref(), Some("file.import"));

        ctrl.modal.refresh_entries_if_needed();
        let names: Vec<&str> = ctrl.modal.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["subdir", "cut.dxf"]);
    }

    #[test]
    fn save_modal_appends_default_extension_when_omitted() {
        let dir = tempfile::tempdir().unwrap();
        let mut modal = FileBrowserModal::default();
        modal.open_dialog(
            "Save Drawing",
            FileDialogMode::Save {
                default_name: "bracket".to_string(),
            },
            &[FileFilter::new("rslaser drawing", &["rsz"])],
            "file.save_as",
            Some(dir.path()),
        );
        assert_eq!(
            modal.resolve_save_path(),
            Some(dir.path().join("bracket.rsz"))
        );

        modal.filename_input = "custom.chf".to_string();
        assert_eq!(
            modal.resolve_save_path(),
            Some(dir.path().join("custom.chf"))
        );
    }
}
