# Packaging Pure-Rust `rslaser`

The pure-Rust `rslaser` workspace compiles to three standalone, 100% C++-free binaries with zero Qt/PySide6, GEOS, Clipper2, OpenSSL, or Python runtime dependencies:

| Binary | Purpose |
| --- | --- |
| `rslaser` | Desktop CAD/CAM & MCC100 controller UI (`egui`/`eframe`, WGSL + `tiny-skia` canvas) |
| `rslaser-cli` | Headless automation CLI (`compile`, `estimate`, `nest`, `validate`, `convert`, `queue`, `plugin`, `diag-bundle`) |
| `rslaser-cardsim` | Standalone pessimistic MCC100 motion card simulator |

## Local Build, Audit & Smoke Verification

```bash
export PATH="$HOME/.cargo/bin:$PATH"

# Build release binaries with symbol tables retained so check_no_fma.py can inspect parity_ports;
# build_release.py strips only the staged distribution copies.
CARGO_PROFILE_RELEASE_STRIP=none cargo build --workspace --release

# Verify zero C++ runtime libs/symbols and zero banned Cargo.lock crates
python3 packaging/check_zero_cpp.py \
  target/release/rslaser target/release/rslaser-cli target/release/rslaser-cardsim

# Verify zero FMA instructions inside rslaser_parity_ports and all rslaser_* crates
python3 packaging/check_no_fma.py --require-symbols \
  target/release/rslaser-cli target/release/rslaser

# Stage, audit, smoke-test packaged binaries, archive, and emit target/dist/SHA256SUMS
python3 packaging/build_release.py --smoke
```

Artifacts written under `target/dist/`:
- `rslaser-<version>-linux-x86_64.tar.gz` / `rslaser-<version>-linux-aarch64.tar.gz`
- `rslaser-<version>-windows-x86_64.zip`
- `rslaser-<version>-macos-aarch64.tar.gz` (`rslaser.app` bundle)
- `SHA256SUMS` (archive digests, compatible with `sha256sum -c`)
- `build-info.json` (binary strip sizes, archive hash, audit & smoke reports)

## Supply-Chain & Binary Gates

- **`deny.toml` (`cargo-deny` v2)**: Allows only permissive licenses plus `MPL-2.0` (file-level copyleft for `jagua-rs` 2.0), rejecting GPL/LGPL/AGPL/SSPL/non-commercial licenses. Explicitly bans C++ and OpenSSL wrapper crates (`geos`, `geos-sys`, `clipper2-sys`, `aws-lc-sys`, `aws-lc-rs`, `openssl`, `openssl-sys`, `bzip2-sys`, `zstd-sys`, `harfbuzz-sys`, `ruckig-sys`, `cxx`, `cpp`, `native-tls`) and restricts sources to crates.io.
- **`packaging/check_zero_cpp.py`**: Inspects ELF (`readelf -d`/`ldd`/`nm`), Mach-O (`otool -L`/`nm -u`), and PE (`llvm-readobj`/`dumpbin`) binaries plus `Cargo.lock`, refusing `libstdc++`, `libc++`, `msvcp140`, `vcruntime140_1`, `__gxx_personality_v0`, `__cxa_throw`, and banned crates.
- **`packaging/check_no_fma.py`**: Disassembles with `objdump`/`llvm-objdump`/`dumpbin` and fails if any hardware FMA instruction (`vfmadd*`, `vfmsub*`, `vfnmadd*`, `fnmadd*`, `fmadd`, `fmsub`, `fmla`, `fmls`) appears inside `rslaser_parity_ports` (`crtmath`, `curvetable`, `smooth`, `profile`, `planner`, `sampling`, etc.) or any other `rslaser_*` crate symbol. Runtime-dispatched SIMD kernels in non-parity rendering crates (e.g., `fearless_simd`, `vello_cpu`, `image`) are logged separately for transparency.

## Platform Notes

### macOS (`aarch64-apple-darwin`)

- `packaging/macos/Info.plist`: Configures `CFBundleIdentifier` (`io.github.rslaser`), `NSHighResolutionCapable`, document associations (`.chf`, `.rsz`, `.nestproj`, `.dxf`, `.svg`, `.nc`, `.gcode`), and **`NSLocalNetworkUsageDescription`** (required on macOS 15+ Sequoia so UDP/TCP traffic to the MCC100 controller at `10.1.1.168:502` is permitted).
- `packaging/macos/entitlements.plist`: Grants `com.apple.security.cs.allow-jit` for the embedded `wasmtime` 52.0 Cranelift JIT compiler (`.rsplugin` sandbox) under Hardened Runtime. It intentionally omits `allow-unsigned-executable-memory` and `disable-library-validation`.
- `packaging/macos/sign_macos.sh`: Signs nested Mach-O executables inside-out, verifies the `.app` bundle, and notarises/staples when `MACOS_SIGN_IDENTITY` and `notarytool` secrets are set (no-op exit `0` otherwise).

Sequence for signed macOS releases:
```bash
python3 packaging/build_release.py --target aarch64-apple-darwin --stage-only
packaging/macos/sign_macos.sh target/dist/stage/rslaser.app
python3 packaging/build_release.py --target aarch64-apple-darwin --skip-stage --smoke
```

### Linux (`x86_64` & `aarch64`)

Release archives include:
- `share/applications/io.github.rslaser.desktop` and `share/icons/hicolor/scalable/apps/io.github.rslaser.svg`
- `share/udev/99-rslaser-xhc-pendant.rules` granting non-root `hidraw` access (`MODE="0660"`, `GROUP="plugdev"`, `TAG+="uaccess"`) for XHC wireless USB HID pendants (`ATTRS{idVendor}=="10ce"` and all 20 accepted PIDs from `crates/rslaser-devices/src/pendant.rs::PIDS`):
  ```bash
  sudo cp share/udev/99-rslaser-xhc-pendant.rules /etc/udev/rules.d/
  sudo udevadm control --reload-rules
  sudo udevadm trigger --subsystem-match=hidraw
  ```

## CI, Parity Guard & Release Provenance

- `.github/workflows/ci.yml`: Cross-OS matrix (`ubuntu-24.04`, `ubuntu-24.04-arm`, `windows-2022`, `macos-14`) running `cargo fmt --check`, `cargo check --workspace --tests` (`RUSTFLAGS="-D warnings"`), `cargo-deny check`, `cargo test --workspace`, `sdk/` Wasm plugin build (when `sdk/` is present), `check_zero_cpp.py`, and `check_no_fma.py`.
- `.github/workflows/parity-guard.yml`: Blocks changes under `crates/rslaser-parity-ports/**` or `test-fixtures/golden_rust/**` unless the PR has the `parity-change` label or a commit carries a `Parity-Change: <reason>` trailer.
- `.github/workflows/release.yml`: Tag-triggered (`v*`) 4-target build matrix running `build_release.py --smoke`, optional signing, combined `SHA256SUMS`, `.rsplugin` SDK template attachment, and Sigstore SLSA build provenance via `actions/attest-build-provenance@v2`:
  ```bash
  gh attestation verify target/dist/rslaser-0.1.0-linux-x86_64.tar.gz --repo <owner>/<repo>
  ```
