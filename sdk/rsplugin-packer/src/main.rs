//! `rsplugin-packer`: pure-Rust bundler, WebAssembly Component encoder,
//! Ed25519 signer, verifier, and repository index generator for `.rsplugin`
//! Plugin API v3 packages.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use wasmparser::{Parser as WasmParser, Payload};
use wit_component::{ComponentEncoder, StringEncoding};
use wit_parser::Resolve;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MANIFEST_NAME: &str = "rslaser-plugin.toml";
const MAX_MANIFEST_BYTES: usize = 64 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "rsplugin-packer",
    about = "Package, encode, Ed25519-sign, verify, and index rslaser v3 .rsplugin bundles"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generate a fresh Ed25519 signing/verifying keypair (64-char hex files).
    Keygen {
        /// Output directory for key files.
        #[arg(long)]
        out_dir: PathBuf,
        /// Base filename prefix (writes `<name>.key` and `<name>.pub`).
        #[arg(long, default_value = "rsplugin")]
        name: String,
    },
    /// Encode a core `.wasm` module (or existing component) into a valid
    /// `.rsplugin` ZIP bundle with `rslaser-plugin.toml`, `SHA256SUMS`, `RECORD`,
    /// optional `icon.svg`, and optional `SIGNATURE.ed25519`.
    Pack {
        /// Path to `rslaser-plugin.toml`.
        #[arg(long)]
        manifest: PathBuf,
        /// Compiled guest `.wasm` module or component.
        #[arg(long)]
        wasm: PathBuf,
        /// Optional path to `rslaser-plugin.wit` (used when embedding metadata
        /// into a core module that does not already carry a `component-type` section).
        #[arg(long)]
        wit: Option<PathBuf>,
        /// WIT world name to encode when `--wit` is supplied.
        #[arg(long, default_value = "rslaser-plugin")]
        world: String,
        /// Optional icon file bundled at `icon.svg` (or matching its filename).
        #[arg(long)]
        icon: Option<PathBuf>,
        /// Optional Ed25519 signing key file (raw 32 bytes or 64-char hex).
        #[arg(long)]
        signing_key: Option<PathBuf>,
        /// Output `.rsplugin` path.
        #[arg(long)]
        output: PathBuf,
        /// Allow `wasi:*` imports in the encoded component (default rejects them
        /// because the rslaser host sandbox grants zero ambient WASI authority).
        #[arg(long)]
        allow_wasi: bool,
    },
    /// Bundle a native IPC executable into a `.rsplugin` archive (`runtime = "native-ipc"`)
    /// with `rslaser-plugin.toml`, `<entry>`, optional `icon.svg`, `SHA256SUMS`, `RECORD`,
    /// and optional `SIGNATURE.ed25519`.
    PackNative {
        /// Path to `rslaser-plugin.toml` (`runtime = "native-ipc"`).
        #[arg(long)]
        manifest: PathBuf,
        /// Compiled native add-on executable.
        #[arg(long)]
        binary: PathBuf,
        /// Override `plugin.entry` filename inside the archive.
        #[arg(long)]
        entry_name: Option<String>,
        /// Override `plugin.platform` (e.g., `linux-x86_64`, `windows-x86_64`, `macos-aarch64`).
        #[arg(long)]
        platform: Option<String>,
        /// Optional icon file bundled at `icon.svg` (or matching its filename).
        #[arg(long)]
        icon: Option<PathBuf>,
        /// Optional Ed25519 signing key file (raw 32 bytes or 64-char hex).
        #[arg(long)]
        signing_key: Option<PathBuf>,
        /// Output `.rsplugin` path.
        #[arg(long)]
        output: PathBuf,
    },
    /// Add or replace `SIGNATURE.ed25519` inside an existing `.rsplugin` archive.
    Sign {
        /// Input `.rsplugin` archive.
        #[arg(long)]
        package: PathBuf,
        /// Ed25519 signing key file (raw 32 bytes or 64-char hex).
        #[arg(long)]
        signing_key: PathBuf,
        /// Optional output path (defaults to overwriting `--package`).
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Verify a `.rsplugin` archive's manifest, hashes, component validity,
    /// and optional Ed25519 signature.
    Verify {
        /// `.rsplugin` archive to inspect.
        package: PathBuf,
        /// Optional trusted Ed25519 public key file (raw 32 bytes or 64-char hex).
        #[arg(long)]
        pubkey: Option<PathBuf>,
        /// Allow `wasi:*` imports in the component.
        #[arg(long)]
        allow_wasi: bool,
    },
    /// Generate `rslaser-plugin-index.json` (and optional `SHA256SUMS`) from one or
    /// more `.rsplugin` bundles.
    Index {
        /// `.rsplugin` bundle files to include.
        #[arg(required = true)]
        packages: Vec<PathBuf>,
        /// Output JSON path (e.g., `dist/rslaser-plugin-index.json`).
        #[arg(long)]
        output: PathBuf,
        /// Repository display name.
        #[arg(long, default_value = "rslaser Plugin Repository")]
        name: String,
        /// Repository homepage URL.
        #[arg(long)]
        homepage: Option<String>,
        /// Optional base URL prefix joined with each bundle filename.
        #[arg(long)]
        base_url: Option<String>,
        /// Optional source repository URL recorded on plugin entries.
        #[arg(long)]
        source: Option<String>,
        /// Optional license identifier (e.g., `MIT`).
        #[arg(long)]
        license: Option<String>,
        /// Optional author string.
        #[arg(long)]
        author: Option<String>,
        /// Optional Ed25519 public key file to embed in index metadata.
        #[arg(long)]
        pubkey: Option<PathBuf>,
        /// Optional ISO-8601 published timestamp string.
        #[arg(long)]
        published: Option<String>,
        /// Optional path to write bundle-level `SHA256SUMS`.
        #[arg(long)]
        sha256sums: Option<PathBuf>,
    },
}

fn default_runtime() -> String {
    "wasm".to_string()
}

fn default_platform() -> String {
    "any".to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Permissions {
    #[serde(default)]
    network: Vec<String>,
    #[serde(default)]
    files: bool,
    #[serde(default)]
    document: bool,
    #[serde(default)]
    orders: bool,
    #[serde(default)]
    queue: bool,
    #[serde(default)]
    machine: bool,
    #[serde(default)]
    secrets: bool,
    #[serde(default)]
    pendant: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PluginManifest {
    id: String,
    name: String,
    version: String,
    entry: String,
    #[serde(default = "default_runtime")]
    runtime: String,
    #[serde(default = "default_platform")]
    platform: String,
    api: String,
    rslaser: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    min_mode: String,
    #[serde(default)]
    permissions: Permissions,
}

#[derive(Debug, Deserialize)]
struct ManifestFile {
    plugin: PluginManifest,
    #[serde(default)]
    permissions: Permissions,
}

#[derive(Debug, Serialize)]
struct PluginIndex {
    format: &'static str,
    version: u32,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    homepage: Option<String>,
    plugins: Vec<IndexPlugin>,
}

#[derive(Debug, Serialize)]
struct IndexPlugin {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    homepage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    authors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    license: Option<String>,
    versions: Vec<IndexVersion>,
}

#[derive(Debug, Serialize, Deserialize)]
struct IndexVersion {
    version: String,
    runtime: String,
    platform: String,
    url: String,
    sha256: String,
    size: u64,
    api: String,
    rslaser: String,
    entry: String,
    permissions: Permissions,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature_ed25519_pubkey: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    published: Option<String>,
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let s = text.trim();
    if !s.len().is_multiple_of(2) {
        bail!("hex string has odd length ({})", s.len());
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => bail!("invalid hex byte: 0x{b:02x}"),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex_encode(&hasher.finalize())
}

fn sha256_b64url_nopad(bytes: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(43);
    for chunk in digest.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TBL[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TBL[((triple >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TBL[(triple & 0x3F) as usize] as char);
        }
    }
    out
}

fn load_key32(path: &Path) -> Result<[u8; 32]> {
    let raw = fs::read(path).with_context(|| format!("reading key file {}", path.display()))?;
    if raw.len() == 32 {
        let mut out = [0u8; 32];
        out.copy_from_slice(&raw);
        return Ok(out);
    }
    let text = std::str::from_utf8(&raw).with_context(|| {
        format!(
            "key {} is neither 32 raw bytes nor UTF-8 hex",
            path.display()
        )
    })?;
    let decoded = hex_decode(text)?;
    let arr: [u8; 32] = decoded
        .try_into()
        .map_err(|_| anyhow::anyhow!("key {} must decode to 32 bytes", path.display()))?;
    Ok(arr)
}

fn load_signing_key(path: &Path) -> Result<SigningKey> {
    Ok(SigningKey::from_bytes(&load_key32(path)?))
}

fn load_verifying_key(path: &Path) -> Result<VerifyingKey> {
    VerifyingKey::from_bytes(&load_key32(path)?)
        .map_err(|e| anyhow::anyhow!("invalid Ed25519 verifying key {}: {e}", path.display()))
}

fn is_valid_plugin_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() < 2 || bytes.len() > 32 {
        return false;
    }
    bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

fn is_safe_relative_path(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.starts_with('\\') || name.contains('\\') {
        return false;
    }
    !name
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
}

fn parse_and_validate_manifest(toml_text: &str) -> Result<PluginManifest> {
    if toml_text.len() > MAX_MANIFEST_BYTES {
        bail!("manifest exceeds {MAX_MANIFEST_BYTES} bytes");
    }
    let parsed: ManifestFile = toml::from_str(toml_text).context("parsing rslaser-plugin.toml")?;
    let mut m = parsed.plugin;
    m.permissions = parsed.permissions;

    let mut errs = Vec::new();
    if !is_valid_plugin_id(&m.id) {
        errs.push(format!(
            "plugin.id '{}' must match ^[a-z][a-z0-9_]{{1,31}}$",
            m.id
        ));
    }
    if m.name.trim().is_empty() || m.name.len() > 80 {
        errs.push("plugin.name must be 1..=80 characters".to_string());
    }
    if m.version.trim().is_empty() {
        errs.push("plugin.version is required".to_string());
    }
    if !is_safe_relative_path(&m.entry) {
        errs.push("plugin.entry must be a safe relative module path".to_string());
    }
    if !matches!(m.runtime.as_str(), "wasm" | "native-ipc") {
        errs.push(format!(
            "plugin.runtime '{}' must be 'wasm' or 'native-ipc'",
            m.runtime
        ));
    }
    let plat = m.platform.as_str();
    let valid_platform = plat == "any"
        || (plat.contains('-')
            && plat
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'));
    if !valid_platform {
        errs.push(format!(
            "plugin.platform '{}' must be 'any' or an os-arch identifier",
            m.platform
        ));
    }
    if m.api.trim().is_empty() {
        errs.push("plugin.api is required".to_string());
    }
    if m.rslaser.trim().is_empty() {
        errs.push("plugin.rslaser is required".to_string());
    }
    if m.summary.len() > 200 {
        errs.push("plugin.summary must be at most 200 characters".to_string());
    }
    if !m.min_mode.is_empty() && !matches!(m.min_mode.as_str(), "operator" | "engineer" | "service")
    {
        errs.push(format!(
            "plugin.min_mode '{}' must be operator, engineer, or service",
            m.min_mode
        ));
    }
    if m.permissions.network.len() > 64 {
        errs.push("permissions.network must contain at most 64 entries".to_string());
    }
    if !errs.is_empty() {
        bail!("manifest validation failed:\n  - {}", errs.join("\n  - "));
    }
    Ok(m)
}

fn has_component_type_section(module_bytes: &[u8]) -> Result<bool> {
    for payload in WasmParser::new(0).parse_all(module_bytes) {
        if let Payload::CustomSection(reader) = payload? {
            if reader.name() == "component-type" || reader.name().starts_with("component-type:") {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn collect_component_imports(component_bytes: &[u8]) -> Result<Vec<String>> {
    let mut imports = Vec::new();
    for payload in WasmParser::new(0).parse_all(component_bytes) {
        if let Payload::ComponentImportSection(reader) = payload? {
            for item in reader {
                let imp = item?;
                imports.push(imp.name.name.to_string());
            }
        }
    }
    Ok(imports)
}

fn encode_to_component(
    wasm_bytes: &[u8],
    wit_path: Option<&Path>,
    world_name: &str,
    allow_wasi: bool,
) -> Result<Vec<u8>> {
    let component_bytes = if WasmParser::is_component(wasm_bytes) {
        wasm_bytes.to_vec()
    } else {
        let mut module = wasm_bytes.to_vec();
        if let Some(wit) = wit_path {
            if !has_component_type_section(&module)? {
                let mut resolve = Resolve::new();
                let pkg = if wit.is_dir() {
                    resolve
                        .push_dir(wit)
                        .with_context(|| format!("parsing WIT directory {}", wit.display()))?
                        .0
                } else {
                    resolve
                        .push_file(wit)
                        .with_context(|| format!("parsing WIT file {}", wit.display()))?
                };
                let world = resolve
                    .select_world(&[pkg], Some(world_name))
                    .with_context(|| format!("selecting WIT world '{world_name}'"))?;
                wit_component::embed_component_metadata(
                    &mut module,
                    &resolve,
                    world,
                    StringEncoding::UTF8,
                    false,
                )
                .context("embedding component-type metadata")?;
            }
        } else if !has_component_type_section(&module)? {
            bail!(
                "input core .wasm module lacks a `component-type` custom section; pass --wit <path-to-rslaser-plugin.wit>"
            );
        }

        ComponentEncoder::default()
            .module(&module)
            .context("loading core module into ComponentEncoder")?
            .validate(true)
            .encode()
            .context("encoding WebAssembly Component")?
    };

    let imports = collect_component_imports(&component_bytes)?;
    let wasi_imports: Vec<&str> = imports
        .iter()
        .map(String::as_str)
        .filter(|name| name.starts_with("wasi:"))
        .collect();
    if !wasi_imports.is_empty() && !allow_wasi {
        bail!(
            "encoded component imports ambient WASI interfaces ({}) which rslaser's sandbox does not link; compile guest as no_std wasm32-unknown-unknown or pass --allow-wasi",
            wasi_imports.join(", ")
        );
    }
    Ok(component_bytes)
}

fn build_integrity_files(entries: &[(String, Vec<u8>)]) -> (Vec<u8>, Vec<u8>) {
    let mut sums = String::new();
    let mut record = String::new();
    for (name, data) in entries {
        sums.push_str(&format!("{}  {name}\n", sha256_hex(data)));
        record.push_str(&format!(
            "{name},sha256={},{}\n",
            sha256_b64url_nopad(data),
            data.len()
        ));
    }
    (sums.into_bytes(), record.into_bytes())
}

fn write_rsplugin_archive(
    out_path: &Path,
    payload_entries: Vec<(String, Vec<u8>)>,
    executable_entry: Option<&str>,
    signature: Option<Vec<u8>>,
) -> Result<()> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let (sums, record) = build_integrity_files(&payload_entries);
    let file =
        fs::File::create(out_path).with_context(|| format!("creating {}", out_path.display()))?;
    let mut zw = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    for (name, data) in &payload_entries {
        if !is_safe_relative_path(name) {
            bail!("refusing unsafe archive path '{name}'");
        }
        let entry_opts = if executable_entry == Some(name.as_str()) {
            opts.unix_permissions(0o755)
        } else {
            opts
        };
        zw.start_file(name, entry_opts)?;
        zw.write_all(data)?;
    }
    zw.start_file("SHA256SUMS", opts)?;
    zw.write_all(&sums)?;
    zw.start_file("RECORD", opts)?;
    zw.write_all(&record)?;
    if let Some(sig) = signature {
        zw.start_file("SIGNATURE.ed25519", opts)?;
        zw.write_all(&sig)?;
    }
    zw.finish()?;
    Ok(())
}

fn verify_archive(
    package: &Path,
    pubkey: Option<&Path>,
    allow_wasi: bool,
) -> Result<(PluginManifest, String, bool, Vec<String>)> {
    let file = fs::File::open(package).with_context(|| format!("opening {}", package.display()))?;
    let mut archive = ZipArchive::new(file).context("opening ZIP archive")?;

    let mut files = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name()?.to_string();
        if !is_safe_relative_path(&name) {
            bail!("unsafe path in archive: '{name}'");
        }
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        files.insert(name, buf);
    }

    let manifest_bytes = files
        .get(MANIFEST_NAME)
        .with_context(|| format!("missing {MANIFEST_NAME}"))?;
    let manifest_text = std::str::from_utf8(manifest_bytes).context("manifest is not UTF-8")?;
    let manifest = parse_and_validate_manifest(manifest_text)?;

    let entry_bytes = files
        .get(&manifest.entry)
        .with_context(|| format!("missing entry '{}'", manifest.entry))?;
    if entry_bytes.is_empty() {
        bail!("entry '{}' is empty", manifest.entry);
    }

    let imports = if manifest.runtime == "wasm" {
        if !WasmParser::is_component(entry_bytes) {
            bail!("entry '{}' is not a WebAssembly Component", manifest.entry);
        }
        let mut validator = wasmparser::Validator::new();
        validator
            .validate_all(entry_bytes)
            .context("validating WebAssembly Component")?;
        let imports = collect_component_imports(entry_bytes)?;
        let wasi_imports: Vec<&str> = imports
            .iter()
            .map(String::as_str)
            .filter(|name| name.starts_with("wasi:"))
            .collect();
        if !wasi_imports.is_empty() && !allow_wasi {
            bail!(
                "component imports WASI interfaces: {}",
                wasi_imports.join(", ")
            );
        }
        imports
    } else {
        Vec::new()
    };

    let actual_hex = sha256_hex(entry_bytes);
    let actual_b64 = sha256_b64url_nopad(entry_bytes);

    if let Some(sums_bytes) = files.get("SHA256SUMS") {
        let sums = std::str::from_utf8(sums_bytes).context("SHA256SUMS is not UTF-8")?;
        for line in sums.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(digest), Some(name)) = (parts.next(), parts.next()) else {
                continue;
            };
            let norm = name.trim_start_matches(['*', '.']).trim_start_matches('/');
            let data = files
                .get(norm)
                .with_context(|| format!("SHA256SUMS lists missing file '{norm}'"))?;
            let got = sha256_hex(data);
            if !digest.eq_ignore_ascii_case(&got) {
                bail!("SHA256SUMS mismatch for '{norm}'");
            }
        }
    }

    if let Some(rec_bytes) = files.get("RECORD") {
        let rec = std::str::from_utf8(rec_bytes).context("RECORD is not UTF-8")?;
        for line in rec.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields = line.split(',');
            let (Some(path), Some(hash_field)) = (fields.next(), fields.next()) else {
                continue;
            };
            let path = path.trim();
            if path == manifest.entry {
                let digest = hash_field.trim();
                let ok = if let Some(b64) = digest.strip_prefix("sha256=") {
                    b64 == actual_b64 || b64.eq_ignore_ascii_case(&actual_hex)
                } else {
                    digest.eq_ignore_ascii_case(&actual_hex)
                };
                if !ok {
                    bail!("RECORD digest mismatch for '{}'", manifest.entry);
                }
                if let Some(sz) = fields.next()
                    && !sz.trim().is_empty()
                    && sz.trim().parse::<usize>().ok() != Some(entry_bytes.len())
                {
                    bail!("RECORD size mismatch for '{}'", manifest.entry);
                }
            }
        }
    }

    let sig_bytes = files
        .get("SIGNATURE.ed25519")
        .or_else(|| files.get("SIGNATURE"))
        .or_else(|| files.get(&format!("{}.sig", manifest.entry)));

    let sig_verified = if let Some(raw_sig) = sig_bytes {
        let sig = Signature::from_slice(raw_sig).context("invalid Ed25519 signature bytes")?;
        if let Some(pk_path) = pubkey {
            let vk = load_verifying_key(pk_path)?;
            vk.verify(entry_bytes, &sig)
                .context("Ed25519 signature verification failed")?;
            true
        } else {
            false
        }
    } else if pubkey.is_some() {
        bail!("archive is unsigned but --pubkey was supplied");
    } else {
        false
    };

    Ok((manifest, actual_hex, sig_verified, imports))
}

fn cmd_keygen(out_dir: &Path, name: &str) -> Result<()> {
    fs::create_dir_all(out_dir)?;
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| anyhow::anyhow!("CSPRNG failed: {e}"))?;
    let sk = SigningKey::from_bytes(&seed);
    let vk = sk.verifying_key();

    let sk_path = out_dir.join(format!("{name}.key"));
    let pk_path = out_dir.join(format!("{name}.pub"));
    fs::write(&sk_path, format!("{}\n", hex_encode(&seed)))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&sk_path, fs::Permissions::from_mode(0o600));
    }
    fs::write(&pk_path, format!("{}\n", hex_encode(vk.as_bytes())))?;
    println!("Wrote signing key : {}", sk_path.display());
    println!("Wrote public key  : {}", pk_path.display());
    println!("Public key (hex)  : {}", hex_encode(vk.as_bytes()));
    Ok(())
}

fn cmd_pack(
    manifest_path: &Path,
    wasm_path: &Path,
    wit_path: Option<&Path>,
    world: &str,
    icon_path: Option<&Path>,
    signing_key: Option<&Path>,
    output: &Path,
    allow_wasi: bool,
) -> Result<()> {
    let manifest_text = fs::read_to_string(manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = parse_and_validate_manifest(&manifest_text)?;
    let raw_wasm =
        fs::read(wasm_path).with_context(|| format!("reading {}", wasm_path.display()))?;
    let component_bytes = encode_to_component(&raw_wasm, wit_path, world, allow_wasi)?;
    let imports = collect_component_imports(&component_bytes)?;

    let mut payload = vec![
        (MANIFEST_NAME.to_string(), manifest_text.into_bytes()),
        (manifest.entry.clone(), component_bytes.clone()),
    ];
    if let Some(icon) = icon_path {
        let icon_name = icon
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("icon.svg")
            .to_string();
        payload.push((icon_name, fs::read(icon)?));
    }

    let signature = if let Some(sk_path) = signing_key {
        let sk = load_signing_key(sk_path)?;
        Some(sk.sign(&component_bytes).to_bytes().to_vec())
    } else {
        None
    };

    let signed = signature.is_some();
    write_rsplugin_archive(output, payload, None, signature)?;
    println!(
        "Packed {} ({} bytes component, sha256={}, signed={signed}, imports={})",
        output.display(),
        component_bytes.len(),
        sha256_hex(&component_bytes),
        imports.len()
    );
    Ok(())
}

fn rewrite_manifest_overrides(
    manifest_text: &str,
    entry_name: Option<&str>,
    platform: Option<&str>,
) -> Result<String> {
    if entry_name.is_none() && platform.is_none() {
        return Ok(manifest_text.to_string());
    }
    let mut doc: toml::Value =
        toml::from_str(manifest_text).context("parsing rslaser-plugin.toml")?;
    let plugin_tbl = doc
        .get_mut("plugin")
        .and_then(toml::Value::as_table_mut)
        .context("manifest missing [plugin] table")?;
    if let Some(e) = entry_name {
        plugin_tbl.insert("entry".to_string(), toml::Value::String(e.to_string()));
    }
    if let Some(p) = platform {
        plugin_tbl.insert("platform".to_string(), toml::Value::String(p.to_string()));
    }
    toml::to_string_pretty(&doc).context("serializing updated rslaser-plugin.toml")
}

#[allow(clippy::too_many_arguments)]
fn cmd_pack_native(
    manifest_path: &Path,
    binary_path: &Path,
    entry_name: Option<&str>,
    platform: Option<&str>,
    icon_path: Option<&Path>,
    signing_key: Option<&Path>,
    output: &Path,
) -> Result<()> {
    let raw_manifest = fs::read_to_string(manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest_text = rewrite_manifest_overrides(&raw_manifest, entry_name, platform)?;
    let manifest = parse_and_validate_manifest(&manifest_text)?;
    if manifest.runtime != "native-ipc" {
        bail!(
            "pack-native requires plugin.runtime = \"native-ipc\" (got '{}')",
            manifest.runtime
        );
    }
    let bin_bytes =
        fs::read(binary_path).with_context(|| format!("reading {}", binary_path.display()))?;
    if bin_bytes.is_empty() {
        bail!("native binary '{}' is empty", binary_path.display());
    }

    let mut payload = vec![
        (MANIFEST_NAME.to_string(), manifest_text.into_bytes()),
        (manifest.entry.clone(), bin_bytes.clone()),
    ];
    if let Some(icon) = icon_path {
        let icon_name = icon
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("icon.svg")
            .to_string();
        payload.push((icon_name, fs::read(icon)?));
    }

    let signature = if let Some(sk_path) = signing_key {
        let sk = load_signing_key(sk_path)?;
        Some(sk.sign(&bin_bytes).to_bytes().to_vec())
    } else {
        None
    };

    let signed = signature.is_some();
    write_rsplugin_archive(output, payload, Some(&manifest.entry), signature)?;
    println!(
        "Packed native-ipc {} ({} bytes, platform={}, entry={}, sha256={}, signed={signed})",
        output.display(),
        bin_bytes.len(),
        manifest.platform,
        manifest.entry,
        sha256_hex(&bin_bytes)
    );
    Ok(())
}

fn cmd_sign(package: &Path, signing_key: &Path, output: Option<&Path>) -> Result<()> {
    let sk = load_signing_key(signing_key)?;
    let file = fs::File::open(package).with_context(|| format!("opening {}", package.display()))?;
    let mut archive = ZipArchive::new(file)?;
    let mut payload = Vec::new();
    let mut manifest_text = None;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let name = entry.name()?.to_string();
        if matches!(
            name.as_str(),
            "SHA256SUMS" | "RECORD" | "SIGNATURE" | "SIGNATURE.ed25519"
        ) || name.ends_with(".sig")
        {
            continue;
        }
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        if name == MANIFEST_NAME {
            manifest_text = Some(String::from_utf8(buf.clone())?);
        }
        payload.push((name, buf));
    }

    let manifest = parse_and_validate_manifest(
        manifest_text
            .as_deref()
            .context("archive missing rslaser-plugin.toml")?,
    )?;
    let wasm_bytes = payload
        .iter()
        .find(|(n, _)| n == &manifest.entry)
        .map(|(_, b)| b.clone())
        .with_context(|| format!("archive missing '{}'", manifest.entry))?;

    let sig = sk.sign(&wasm_bytes).to_bytes().to_vec();
    let out = output.unwrap_or(package);
    let exec_entry = (manifest.runtime == "native-ipc").then_some(manifest.entry.as_str());
    write_rsplugin_archive(out, payload, exec_entry, Some(sig))?;
    println!("Signed {} -> {}", package.display(), out.display());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_index(
    packages: &[PathBuf],
    output: &Path,
    repo_name: &str,
    homepage: Option<String>,
    base_url: Option<String>,
    source: Option<String>,
    license: Option<String>,
    author: Option<String>,
    pubkey: Option<&Path>,
    published: Option<String>,
    sha256sums_path: Option<&Path>,
) -> Result<()> {
    let pubkey_hex = if let Some(pk) = pubkey {
        Some(hex_encode(load_verifying_key(pk)?.as_bytes()))
    } else {
        None
    };

    let mut grouped: BTreeMap<String, IndexPlugin> = BTreeMap::new();
    let mut bundle_sums = String::new();

    for pkg in packages {
        let (manifest, _wasm_sha, _sig_ok, _imports) = verify_archive(pkg, pubkey, false)?;
        let raw_pkg = fs::read(pkg)?;
        let pkg_sha = sha256_hex(&raw_pkg);
        let file_name = pkg
            .file_name()
            .and_then(|n| n.to_str())
            .with_context(|| format!("invalid filename {}", pkg.display()))?;
        bundle_sums.push_str(&format!("{pkg_sha}  {file_name}\n"));

        let url = if let Some(base) = &base_url {
            format!("{}/{file_name}", base.trim_end_matches('/'))
        } else {
            file_name.to_string()
        };

        let entry = grouped
            .entry(manifest.id.clone())
            .or_insert_with(|| IndexPlugin {
                id: manifest.id.clone(),
                name: manifest.name.clone(),
                summary: manifest.summary.clone(),
                homepage: homepage.clone(),
                source: source.clone(),
                authors: author.clone().into_iter().collect(),
                license: license.clone(),
                versions: Vec::new(),
            });
        entry.versions.push(IndexVersion {
            version: manifest.version,
            runtime: manifest.runtime,
            platform: manifest.platform,
            url,
            sha256: pkg_sha,
            size: raw_pkg.len() as u64,
            api: manifest.api,
            rslaser: manifest.rslaser,
            entry: manifest.entry,
            permissions: manifest.permissions,
            signature_ed25519_pubkey: pubkey_hex.clone(),
            published: published.clone(),
        });
    }

    let index = PluginIndex {
        format: "rslaser-plugin-index",
        version: 1,
        name: repo_name.to_string(),
        homepage,
        plugins: grouped.into_values().collect(),
    };

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(output, serde_json::to_string_pretty(&index)? + "\n")?;
    if let Some(sums_out) = sha256sums_path {
        if let Some(parent) = sums_out.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(sums_out, bundle_sums)?;
    }
    println!(
        "Wrote {} ({} plugin(s))",
        output.display(),
        index.plugins.len()
    );
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Keygen { out_dir, name } => cmd_keygen(&out_dir, &name),
        Command::Pack {
            manifest,
            wasm,
            wit,
            world,
            icon,
            signing_key,
            output,
            allow_wasi,
        } => cmd_pack(
            &manifest,
            &wasm,
            wit.as_deref(),
            &world,
            icon.as_deref(),
            signing_key.as_deref(),
            &output,
            allow_wasi,
        ),
        Command::PackNative {
            manifest,
            binary,
            entry_name,
            platform,
            icon,
            signing_key,
            output,
        } => cmd_pack_native(
            &manifest,
            &binary,
            entry_name.as_deref(),
            platform.as_deref(),
            icon.as_deref(),
            signing_key.as_deref(),
            &output,
        ),
        Command::Sign {
            package,
            signing_key,
            output,
        } => cmd_sign(&package, &signing_key, output.as_deref()),
        Command::Verify {
            package,
            pubkey,
            allow_wasi,
        } => {
            let (manifest, entry_sha, sig_ok, imports) =
                verify_archive(&package, pubkey.as_deref(), allow_wasi)?;
            println!(
                "Verified {} v{} (id={}, runtime={}, platform={}, entry={}, sha256={}, sig_verified={}, imports={})",
                manifest.name,
                manifest.version,
                manifest.id,
                manifest.runtime,
                manifest.platform,
                manifest.entry,
                entry_sha,
                sig_ok,
                imports.join(",")
            );
            Ok(())
        }
        Command::Index {
            packages,
            output,
            name,
            homepage,
            base_url,
            source,
            license,
            author,
            pubkey,
            published,
            sha256sums,
        } => cmd_index(
            &packages,
            &output,
            &name,
            homepage,
            base_url,
            source,
            license,
            author,
            pubkey.as_deref(),
            published,
            sha256sums.as_deref(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_and_plugin_id_roundtrip() {
        let bytes = [0x01u8, 0x23, 0xab, 0xef];
        let h = hex_encode(&bytes);
        assert_eq!(h, "0123abef");
        assert_eq!(hex_decode(&h).unwrap(), bytes);
        assert!(is_valid_plugin_id("box_maker"));
        assert!(!is_valid_plugin_id("box-maker"));
        assert!(!is_valid_plugin_id("BoxMaker"));
        assert!(!is_valid_plugin_id("a"));
    }

    #[test]
    fn safe_relative_paths_and_integrity_entries() {
        assert!(is_safe_relative_path("box_maker.wasm"));
        assert!(is_safe_relative_path("assets/icon.svg"));
        assert!(!is_safe_relative_path("../evil.wasm"));
        assert!(!is_safe_relative_path("/etc/passwd"));
        assert!(!is_safe_relative_path("a\\b.wasm"));
        let (sums, record) = build_integrity_files(&[("box_maker.wasm".into(), b"hello".to_vec())]);
        let sums_s = String::from_utf8(sums).unwrap();
        let rec_s = String::from_utf8(record).unwrap();
        assert!(sums_s.contains("box_maker.wasm"));
        assert!(rec_s.starts_with("box_maker.wasm,sha256="));
        assert!(rec_s.trim_end().ends_with(",5"));
    }

    #[test]
    fn pack_native_verify_and_multiplatform_index_grouping() {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp_packer_native_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let key_sk = SigningKey::from_bytes(&[0x33u8; 32]);
        let sk_path = dir.join("test.key");
        let pk_path = dir.join("test.pub");
        fs::write(&sk_path, hex_encode(&[0x33u8; 32])).unwrap();
        fs::write(&pk_path, hex_encode(key_sk.verifying_key().as_bytes())).unwrap();

        let manifest_path = dir.join("rslaser-plugin.toml");
        fs::write(
            &manifest_path,
            r#"
[plugin]
id = "demo_ipc"
name = "Demo IPC"
version = "0.2.0"
entry = "demo-addon"
runtime = "native-ipc"
platform = "linux-x86_64"
api = "3"
rslaser = ">=0.1"
summary = "Cross-platform test add-on"

[permissions]
pendant = true
"#,
        )
        .unwrap();
        let bin_path = dir.join("demo-bin");
        fs::write(&bin_path, b"#!/bin/sh\necho ok\n").unwrap();

        let mut pkgs = Vec::new();
        for (plat, entry) in [
            ("linux-x86_64", "demo-addon"),
            ("linux-aarch64", "demo-addon"),
            ("windows-x86_64", "demo-addon.exe"),
            ("macos-aarch64", "demo-addon"),
        ] {
            let out = dir.join(format!("demo-ipc-0.2.0-{plat}.rsplugin"));
            cmd_pack_native(
                &manifest_path,
                &bin_path,
                Some(entry),
                Some(plat),
                None,
                Some(&sk_path),
                &out,
            )
            .unwrap();
            let (m, _sha, sig_ok, _imports) = verify_archive(&out, Some(&pk_path), false).unwrap();
            assert_eq!(m.runtime, "native-ipc");
            assert_eq!(m.platform, plat);
            assert_eq!(m.entry, entry);
            assert!(m.permissions.pendant);
            assert!(sig_ok);
            pkgs.push(out);
        }

        let idx_path = dir.join("rslaser-plugin-index.json");
        cmd_index(
            &pkgs,
            &idx_path,
            "Test Repo",
            None,
            Some("https://example.com/releases".to_string()),
            None,
            None,
            None,
            Some(&pk_path),
            None,
            None,
        )
        .unwrap();
        let idx_val: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&idx_path).unwrap()).unwrap();
        let plugins = idx_val["plugins"].as_array().unwrap();
        assert_eq!(
            plugins.len(),
            1,
            "all 4 platform builds must group under 1 plugin"
        );
        let versions = plugins[0]["versions"].as_array().unwrap();
        assert_eq!(versions.len(), 4);
        assert!(versions.iter().all(|v| v["runtime"] == "native-ipc"));
        let _ = fs::remove_dir_all(&dir);
    }
}
