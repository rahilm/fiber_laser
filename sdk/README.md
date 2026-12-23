# rslaser Plugin API v3 SDK (Rust WebAssembly Component)

This directory contains the turnkey Rust SDK for authoring, packaging,
Ed25519-signing, verifying, and publishing sandboxed **Plugin API v3**
(`.rsplugin`) extensions for `rslaser`.

## Contents

| Path | Description |
|---|---|
| `rsplugin-packer/` | Pure-Rust CLI tool that validates `rslaser-plugin.toml`, encodes core `.wasm` modules into WebAssembly Components via `wit-component`, rejects ambient `wasi:*` imports by default, computes `SHA256SUMS` + `RECORD`, signs with Ed25519 (`SIGNATURE.ed25519`), verifies bundles, and generates `rslaser-plugin-index.json`. |
| `rslaser-plugin-template/` | Standalone copy-paste-ready third-party plugin repository (`rslaser-box-maker`, parametric 6-panel finger-joint laser box generator) with its own `[workspace]` table, local `wit/rslaser-plugin.wit`, SVG icon, unit tests, and GitHub Actions release workflow. |

---

## Why Zero-WASI Components (`wasm32-unknown-unknown` + `rsplugin-packer`)?

`rslaser-services` runs plugins inside `wasmtime 52.0` configured **without**
`wasmtime-wasi`. Only the capability-gated `rslaser:plugin/*@3.0.0` host
interfaces are linked into the sandbox:

- A Rust `cdylib` compiled for `wasm32-wasip2` with `std` automatically
  imports `wasi:cli/*`, `wasi:io/*`, and related WASI interfaces, which the
  host intentionally refuses to link so plugins have zero ambient authority
  (no raw sockets, filesystem, clocks, stdio, or environment variables).
- Compiling a `#![no_std]` + `alloc` guest crate for
  `wasm32-unknown-unknown` using `wit-bindgen` (`macros`, `realloc`) and
  `dlmalloc`, then wrapping it into a valid Component Model binary via
  `rsplugin-packer pack`, produces a compact, hermetically sandboxed WebAssembly
  Component with **zero `wasi:*` imports**.
- Both `sdk/rslaser-plugin-template` and `sdk/rsplugin-packer` have standalone
  `[workspace]` tables, so you can copy `rslaser-plugin-template/` directly into
  a new repository and build it independently.

---

## `.rsplugin` Bundle Layout

A `.rsplugin` file is a standard ZIP archive containing only safe relative
paths (no leading `/`, `\`, `.`, or `..`):

```text
rslaser-plugin.toml     # Manifest & declared permissions (<= 64 KiB UTF-8)
<entry>.wasm           # Valid WebAssembly Component targeting world rslaser-plugin
icon.svg               # Optional workspace icon
SHA256SUMS             # Standard hex SHA-256 checksums for bundled files
RECORD                 # PEP-376-style `<path>,sha256=<b64url_nopad>,<byte_len>`
SIGNATURE.ed25519      # Optional raw 64-byte Ed25519 signature over `<entry>.wasm`
```

When verifying with trusted public keys (`rsplugin-packer verify --pubkey` or
`rslaser_services::wasm_plugins::verify_rsplugin_zip`), the verifier checks:

1. Safe archive entry paths and valid manifest fields.
2. Exact SHA-256 match against `SHA256SUMS` and `RECORD` (digest + byte size).
3. Valid WebAssembly Component encoding with zero `wasi:*` imports.
4. Valid Ed25519 signature over the exact `<entry>.wasm` component bytes.

---

## Manifest Schema (`rslaser-plugin.toml`)

```toml
[plugin]
id = "box_maker"                  # Must match ^[a-z][a-z0-9_]{1,31}$
name = "Box Maker"                # 1..=80 chars
version = "0.1.0"
entry = "box_maker.wasm"          # Relative path inside the .rsplugin ZIP
api = "3"
rslaser = ">=0.1"
summary = "Parametric 6-panel finger-joint laser box generator"
min_mode = "operator"             # operator | engineer | service

[permissions]
document = true                   # Read/transactional edit active document
orders = true                     # Submit rows to order book
queue = false                     # Drop drawings into operator-approval intake
files = false                     # Reserved file capability flag
machine = false                   # Privileged machine actions (ALSO requires Service-mode plugins.authority)
secrets = false                   # Namespaced credential storage plugin.<id>.<name>
network = []                      # Lowercase host patterns (e.g. "api.example.com", "*.cdn.example.com")
```

### Runtime Security Invariants

- **Fuel metering**: Every instantiation and call runs under an explicit fuel
  budget (`DEFAULT_FUEL_LIMIT = 10_000_000`). Infinite loops trap with
  `PluginError::FuelExhausted`.
- **Reserved command prefixes**: Guest commands returned by `describe()` must
  never start with `run.`, `shell.`, or `workspace.`.
- **Configuration isolation**: `host-config.set-plugin-setting` writes strictly
  under `plugin.<id>.*`. Attempts to touch `safety.*`, `plugins.authority`,
  `plugins.allowlist`, or another plugin's namespace return `permission-denied`
  and are recorded in the audit log.
- **Document job lock**: `host-document.apply-parts-json` requires
  `permissions.document = true` and returns `job-active-locked` while a cut job
  is active (`paused`, `running`, or `breakpoint`).
- **Network policy**: `host-http.request` requires non-empty
  `permissions.network` AND matching host in runtime `granted_hosts`, forbids
  embedded URL credentials, enforces HTTPS (plain HTTP allowed only for
  `localhost`, `127.0.0.1`, `::1`), caps redirects at 5, strips `Authorization`
  and `Cookie` on cross-host redirects, and caps response bodies at 4 MiB.
- **Privileged machine actions**: `host-machine.request-privileged-action`
  requires **both** `permissions.machine = true` in the manifest **and** an
  active Service-mode `plugins.authority` grant. `host-machine.get-status` is
  read-only and always permitted.

---

## WIT Interfaces (`world rslaser-plugin`)

Host imports provided by `rslaser:plugin@3.0.0`:

| Interface | Functions | Gate |
|---|---|---|
| `host-config` | `get-setting`, `set-plugin-setting` | Read copy; writes scoped to `plugin.<id>.*` |
| `host-secrets` | `get-secret`, `set-secret` | `permissions.secrets = true` |
| `host-http` | `request` | `permissions.network` + `granted_hosts` + HTTPS |
| `host-document` | `get-document-json`, `apply-parts-json` | `permissions.document = true` + `!job_active` |
| `host-shop` | `submit-orders`, `enqueue-intake`, `lookup-technology` | `orders` / `queue` / read-only tech lookup |
| `host-machine` | `get-status`, `request-privileged-action` | Read-only / `machine = true` AND `plugins.authority` |
| `host-ui` | `render-panel`, `notify`, `set-progress` | Always safe declarative UI |

Guest exports implemented by every plugin:

| Export | Purpose |
|---|---|
| `describe() -> plugin-metadata` | Static plugin ID, version, API version, commands, and workspace tabs. |
| `on-activate() -> result<_, string>` | Called once after instantiation and allowlist checks. |
| `invoke-command(cmd-id, args-json) -> result<string, string>` | Execute a registered command with JSON arguments. |
| `render-workspace(workspace-id, state-json) -> result<string, string>` | Push and return a declarative `ui-panel-spec` as JSON. |
| `on-ui-event(workspace-id, event-json) -> result<string, string>` | Handle button clicks and form field changes. |

---

## Declarative UI Panel Schema

Plugins never receive raw GUI widget pointers. Instead, they emit a
`ui-panel-spec` record containing a `title` and ordered `ui-element` items:

- `heading(string)` / `paragraph(string)` / `separator`
- `form-field`: `text`, `multiline`, `number`, `toggle`, `choice`, `secret`
- `table`: responsive columns (`primary`, `secondary`, `compact`), rows, `total-rows`, `empty-text`
- `action-button`: `id`, `label`, `enabled`, `primary`
- `progress`: `message`, optional `fraction`, `cancellable`
- Notifications via `host-ui.notify`: `info`, `warning`, `err`

---

## Quickstart: Build, Sign, Verify, and Index

```bash
# 1. Install the wasm32-unknown-unknown target (one time)
rustup target add wasm32-unknown-unknown

# 2. Run native geometry/logic unit tests
cargo test --manifest-path sdk/rslaser-plugin-template/Cargo.toml --lib

# 3. Compile the zero-WASI guest module
cargo build --manifest-path sdk/rslaser-plugin-template/Cargo.toml \
  --release --target wasm32-unknown-unknown

# 4. Build rsplugin-packer
cargo build --manifest-path sdk/rsplugin-packer/Cargo.toml --release
PACKER=sdk/rsplugin-packer/target/release/rsplugin-packer

# 5. Generate an Ed25519 keypair (KEEP signing.key SECRET — never commit it!)
"$PACKER" keygen --out-dir /tmp/my-plugin-keys --name publisher

# 6. Encode to a WebAssembly Component, bundle, and Ed25519-sign
"$PACKER" pack \
  --manifest sdk/rslaser-plugin-template/rslaser-plugin.toml \
  --wasm sdk/rslaser-plugin-template/target/wasm32-unknown-unknown/release/box_maker.wasm \
  --wit sdk/rslaser-plugin-template/wit/rslaser-plugin.wit \
  --world rslaser-plugin \
  --icon sdk/rslaser-plugin-template/icon.svg \
  --signing-key /tmp/my-plugin-keys/publisher.key \
  --output dist/rslaser-box-maker-0.1.0.rsplugin

# 7. Verify with both rsplugin-packer and rslaser-cli
"$PACKER" verify dist/rslaser-box-maker-0.1.0.rsplugin \
  --pubkey /tmp/my-plugin-keys/publisher.pub
rslaser-cli plugin verify dist/rslaser-box-maker-0.1.0.rsplugin

# 8. Generate rslaser-plugin-index.json + bundle-level SHA256SUMS
"$PACKER" index dist/rslaser-box-maker-0.1.0.rsplugin \
  --output dist/rslaser-plugin-index.json \
  --sha256sums dist/SHA256SUMS \
  --pubkey /tmp/my-plugin-keys/publisher.pub \
  --name "My rslaser Plugin Repository" \
  --license MIT
```

## Publishing a Repository

Host `dist/*.rsplugin`, `dist/rslaser-plugin-index.json`, `dist/SHA256SUMS`, and
your public key (`publisher.pub`) over HTTPS (for example, GitHub Releases via
`rslaser-plugin-template/.github/workflows/release.yml`). Store your hex-encoded
private key solely in the repository secret `RSPLUGIN_SIGNING_KEY`.
