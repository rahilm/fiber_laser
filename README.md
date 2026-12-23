# rslaser (100% Pure-Rust Port)

Complete 100% C++-free Rust port of **rslaser** (cross-platform CAD/CAM & MCC100 Ethernet CNC controller for fiber-laser sheet cutting), built with **`egui` / `eframe`**, a custom **WGSL GPU-instanced + `tiny-skia` cached two-layer 2D CAD canvas**, **`jagua-rs` 2.0** true-shape & irregular-remnant nesting, and a zero-WASI **`wasmtime` WIT Component Model** plugin sandbox.

> **Safety Notice:** As with the Python rebuild (`../rebuild`), the reverse-engineered MCC100 card protocol has not been validated on physical laser hardware. Always validate against `rslaser-cardsim` / `--demo` first, physically disable the laser interlock on first hardware connection, and start with `--laser-off`.

## Quick Start

```bash
export PATH="$HOME/.cargo/bin:$PATH"

# Strict zero-warning workspace & test check across all 25 crates
RUSTFLAGS="-D warnings" cargo check --workspace --tests

# Full 25-crate release test suite (273 tests: 1,238 goldens, Wasm Component e2e, egui_kittest, Wine parity)
cargo test --workspace --release

# Build & smoke-verify release distribution archive (zero-C++ & zero-FMA gates + SHA256SUMS)
CARGO_PROFILE_RELEASE_STRIP=none cargo build --workspace --release
python3 packaging/build_release.py --smoke

# Headless desktop UI smoke check (350 commands, 6 workspaces, 12 Classic Ribbon tabs)
./target/release/rslaser --smoke-test

# Launch interactive desktop UI in demo / simulator mode
./target/release/rslaser --demo

# Headless CLI subcommands (JSON or human-readable output, zero controller/socket dependency)
./target/release/rslaser-cli --json compile ../parity/samples/gear.dxf
./target/release/rslaser-cli --json estimate ../parity/samples/gear.dxf
./target/release/rslaser-cli --json validate ../parity/samples/mix.dxf
./target/release/rslaser-cli --json nest ../parity/samples/gear.dxf --output /tmp/nested.chf
./target/release/rslaser-cli --json plugin verify test-fixtures/files/rslaser-box-maker-0.1.0.rsplugin

# Standalone pessimistic MCC100 card simulator (including Wine MainApp capture-sink drop-in mode)
./target/release/rslaser-cardsim --port 5020 --pessimistic
./target/release/rslaser-cardsim --port 502 --parity-capture-dir /tmp/rslaser-cap

# Pure-Rust live Wine 32-bit DLL & MainApp capture parity runner
./target/release/rslaser-parity --parity-dir ../parity --out-dir parity-out
```

## Plugin SDK (`sdk/`)

See [sdk/README.md](sdk/README.md) for authoring, packaging, and Ed25519-signing zero-WASI WebAssembly Component plugins (`.rsplugin`) against [wit/rslaser-plugin.wit](wit/rslaser-plugin.wit) using `sdk/rsplugin-packer` and `sdk/rslaser-plugin-template`.

## Packaging & CI (`packaging/`, `.github/workflows/`, `deny.toml`)

See [packaging/PACKAGING.md](packaging/PACKAGING.md) for cross-OS single-binary packaging (`linux-x86_64`, `linux-aarch64`, `windows-x86_64`, `macos-aarch64`), `check_zero_cpp.py`, `check_no_fma.py`, macOS 15+ Local Network entitlements, Linux XHC pendant `udev` rules, and Sigstore SLSA provenance attestations.
