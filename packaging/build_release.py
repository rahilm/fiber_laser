#!/usr/bin/env python3
"""Cross-OS release packager, binary auditor, and smoke runner for pure-Rust rslaser.

Produces clean release archives in target/dist/:
  - Linux / Windows: target/dist/rslaser-<version>-<os>-<arch>.{tar.gz,zip}
  - macOS arm64:     target/dist/rslaser-<version>-macos-aarch64.tar.gz (rslaser.app bundle)
Plus:
  - target/dist/SHA256SUMS
  - target/dist/build-info.json

Usage:
  python3 packaging/build_release.py --smoke
  python3 packaging/build_release.py --target aarch64-apple-darwin --stage-only
  # (run packaging/macos/sign_macos.sh target/dist/stage/rslaser.app)
  python3 packaging/build_release.py --target aarch64-apple-darwin --skip-stage --smoke
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
PACKAGING = Path(__file__).resolve().parent

TARGET_MAP = {
    "x86_64-unknown-linux-gnu": ("linux", "x86_64", "tar.gz", False),
    "aarch64-unknown-linux-gnu": ("linux", "aarch64", "tar.gz", False),
    "x86_64-pc-windows-msvc": ("windows", "x86_64", "zip", True),
    "aarch64-apple-darwin": ("macos", "aarch64", "tar.gz", False),
    "x86_64-apple-darwin": ("macos", "x86_64", "tar.gz", False),
}

REQUIRED_ASSETS = (
    "fonts/NotoSansArabic-Regular-subset.ttf",
    "fonts/NotoSansSC-Regular-subset.otf",
    "fonts/OFL-NotoSansArabic.txt",
    "fonts/OFL-NotoSansCJK.txt",
    "i18n/en.json",
    "params/rslaser_params.json",
    "ui/layer_colors.json",
    "ui/icons/app/rslaser.svg",
    "ui/icons/tabler/LICENSE",
)

BINARIES = ("rslaser", "rslaser-cli", "rslaser-cardsim")

MIT_LICENSE_TEXT = """MIT License

Copyright (c) rslaser contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""


def detect_host_target() -> str:
    sys_name = platform.system().lower()
    mach = platform.machine().lower()
    if mach in ("amd64", "x86_64"):
        arch = "x86_64"
    elif mach in ("arm64", "aarch64"):
        arch = "aarch64"
    else:
        raise SystemExit(f"build_release: unsupported architecture: {mach}")
    if sys_name == "linux":
        return f"{arch}-unknown-linux-gnu"
    if sys_name == "windows":
        return f"{arch}-pc-windows-msvc"
    if sys_name == "darwin":
        return f"{arch}-apple-darwin"
    raise SystemExit(f"build_release: unsupported OS: {sys_name}")


def read_workspace_version(cargo_toml: Path) -> str:
    try:
        import tomllib

        with cargo_toml.open("rb") as f:
            data = tomllib.load(f)
        return str(data["workspace"]["package"]["version"])
    except ModuleNotFoundError:
        text = cargo_toml.read_text(encoding="utf-8")
        m = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', text)
        if not m:
            raise SystemExit("build_release: could not determine workspace version from Cargo.toml")
        return m.group(1)


def read_crate_version(lock_path: Path, crate_name: str) -> str:
    if not lock_path.is_file():
        return "unknown"
    try:
        import tomllib

        with lock_path.open("rb") as f:
            data = tomllib.load(f)
        for pkg in data.get("package", []):
            if pkg.get("name") == crate_name:
                return str(pkg.get("version", "unknown"))
    except ModuleNotFoundError:
        text = lock_path.read_text(encoding="utf-8")
        pat = re.compile(
            rf'\[\[package\]\]\s+name\s*=\s*"{re.escape(crate_name)}"\s+version\s*=\s*"([^"]+)"'
        )
        m = pat.search(text)
        if m:
            return m.group(1)
    return "unknown"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def verify_assets(assets_dir: Path) -> list[str]:
    missing = [rel for rel in REQUIRED_ASSETS if not (assets_dir / rel).is_file()]
    if missing:
        raise SystemExit(
            f"build_release: missing required asset(s) in {assets_dir}: {', '.join(missing)}"
        )
    return list(REQUIRED_ASSETS)


def write_licenses(lic_dir: Path, assets_dir: Path, version: str) -> None:
    lic_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(assets_dir / "fonts/OFL-NotoSansArabic.txt", lic_dir / "OFL-NotoSansArabic.txt")
    shutil.copy2(assets_dir / "fonts/OFL-NotoSansCJK.txt", lic_dir / "OFL-NotoSansCJK.txt")
    shutil.copy2(assets_dir / "ui/icons/tabler/LICENSE", lic_dir / "Tabler-Icons-LICENSE.txt")
    (lic_dir / "rslaser-LICENSE.txt").write_text(MIT_LICENSE_TEXT, encoding="utf-8")

    jagua_ver = read_crate_version(ROOT / "Cargo.lock", "jagua-rs")
    third_party = f"""rslaser {version} — Third-Party License Summary
==============================================

rslaser is a 100% pure-Rust, C++-free build (zero libstdc++, libc++, OpenSSL,
GEOS, Clipper2, Qt, or PySide6 dependencies). All dependency licenses are
enforced by `deny.toml` via `cargo-deny`.

Permissive licenses in use include MIT, Apache-2.0, Apache-2.0 WITH LLVM-exception,
BSD-2-Clause, BSD-3-Clause, ISC, Zlib, Unicode-3.0, Unicode-DFS-2016, BSL-1.0,
CC0-1.0, 0BSD, CDLA-Permissive-2.0, OFL-1.1, and Ubuntu-font-1.0.

File-level copyleft notice:
  - jagua-rs {jagua_ver} (MPL-2.0): https://crates.io/crates/jagua-rs/{jagua_ver}
    Used unmodified for true-shape nesting. Source code is available from crates.io.

Bundled assets:
  - Noto Sans Arabic subset font (SIL OFL 1.1): OFL-NotoSansArabic.txt
  - Noto Sans SC subset font (SIL OFL 1.1): OFL-NotoSansCJK.txt
  - Tabler Icons (MIT): Tabler-Icons-LICENSE.txt
"""
    (lic_dir / "THIRD_PARTY_LICENSES.txt").write_text(third_party, encoding="utf-8")


def maybe_strip(binary: Path, os_name: str, skip_strip: bool) -> dict[str, Any]:
    before = binary.stat().st_size
    if skip_strip or os_name == "windows":
        return {"before": before, "after": before, "stripped": False}
    strip_exe = shutil.which("strip")
    if not strip_exe:
        return {"before": before, "after": before, "stripped": False}
    if os_name == "macos":
        cmd = [strip_exe, "-x", str(binary)]
    else:
        cmd = [strip_exe, "--strip-unneeded", str(binary)]
    res = subprocess.run(cmd, capture_output=True, text=True)
    after = binary.stat().st_size
    return {
        "before": before,
        "after": after,
        "stripped": res.returncode == 0 and after < before,
    }


def write_internal_sha256sums(bundle_root: Path) -> None:
    lines: list[str] = []
    for p in sorted(bundle_root.rglob("*")):
        if not p.is_file():
            continue
        rel = p.relative_to(bundle_root).as_posix()
        if rel == "SHA256SUMS":
            continue
        lines.append(f"{sha256_file(p)}  {rel}")
    (bundle_root / "SHA256SUMS").write_text("\n".join(lines) + "\n", encoding="utf-8")


def stage_bundle(
    *,
    version: str,
    target: str,
    bin_dir: Path,
    stage_root: Path,
    skip_strip: bool,
) -> tuple[Path, dict[str, dict[str, Any]], list[Path]]:
    os_name, arch, _ext, is_win = TARGET_MAP[target]
    exe_suffix = ".exe" if is_win else ""
    assets_src = ROOT / "assets"
    verify_assets(assets_src)

    if stage_root.exists():
        shutil.rmtree(stage_root)
    stage_root.mkdir(parents=True, exist_ok=True)

    size_report: dict[str, dict[str, Any]] = {}
    packaged_bins: list[Path] = []

    if os_name == "macos":
        bundle_dir = stage_root / "rslaser.app"
        contents = bundle_dir / "Contents"
        macos_dir = contents / "MacOS"
        res_dir = contents / "Resources"
        macos_dir.mkdir(parents=True, exist_ok=True)
        res_dir.mkdir(parents=True, exist_ok=True)

        info_tpl = (PACKAGING / "macos" / "Info.plist").read_text(encoding="utf-8")
        (contents / "Info.plist").write_text(info_tpl.replace("@VERSION@", version), encoding="utf-8")

        for name in BINARIES:
            src = bin_dir / f"{name}{exe_suffix}"
            if not src.is_file():
                raise SystemExit(f"build_release: missing binary: {src}")
            dst = macos_dir / f"{name}{exe_suffix}"
            shutil.copy2(src, dst)
            os.chmod(dst, 0o755)
            size_report[name] = maybe_strip(dst, os_name, skip_strip)
            packaged_bins.append(dst)

        shutil.copytree(assets_src, res_dir / "assets")
        write_licenses(res_dir / "LICENSES", assets_src, version)
        shutil.copy2(ROOT / "README.md", res_dir / "README.md")
        write_internal_sha256sums(res_dir)

        # Apple Silicon requires valid Mach-O and CFBundle code signatures after `strip -x`.
        # Sign nested executables inside-out with an ad-hoc signature (`-`) and verify the bundle
        # seal; if Developer ID signing is configured in CI, `sign_macos.sh` replaces this seal.
        codesign_exe = shutil.which("codesign")
        if platform.system().lower() == "darwin" and codesign_exe:
            for dst in packaged_bins:
                subprocess.run([codesign_exe, "--force", "--sign", "-", str(dst)], check=True)
            subprocess.run([codesign_exe, "--force", "--sign", "-", str(bundle_dir)], check=True)
            subprocess.run(
                [codesign_exe, "--verify", "--deep", "--strict", str(bundle_dir)],
                check=True,
            )
    else:
        bundle_name = f"rslaser-{version}-{os_name}-{arch}"
        bundle_dir = stage_root / bundle_name
        bundle_dir.mkdir(parents=True, exist_ok=True)

        for name in BINARIES:
            src = bin_dir / f"{name}{exe_suffix}"
            if not src.is_file():
                raise SystemExit(f"build_release: missing binary: {src}")
            dst = bundle_dir / f"{name}{exe_suffix}"
            shutil.copy2(src, dst)
            if not is_win:
                os.chmod(dst, 0o755)
            size_report[name] = maybe_strip(dst, os_name, skip_strip)
            packaged_bins.append(dst)

        shutil.copytree(assets_src, bundle_dir / "assets")
        write_licenses(bundle_dir / "LICENSES", assets_src, version)
        shutil.copy2(ROOT / "README.md", bundle_dir / "README.md")

        if os_name == "linux":
            apps_dir = bundle_dir / "share" / "applications"
            udev_dir = bundle_dir / "share" / "udev"
            icons_dir = bundle_dir / "share" / "icons" / "hicolor" / "scalable" / "apps"
            apps_dir.mkdir(parents=True, exist_ok=True)
            udev_dir.mkdir(parents=True, exist_ok=True)
            icons_dir.mkdir(parents=True, exist_ok=True)
            shutil.copy2(PACKAGING / "linux" / "io.github.rslaser.desktop", apps_dir / "io.github.rslaser.desktop")
            shutil.copy2(PACKAGING / "linux" / "99-rslaser-xhc-pendant.rules", udev_dir / "99-rslaser-xhc-pendant.rules")
            shutil.copy2(assets_src / "ui" / "icons" / "app" / "rslaser.svg", icons_dir / "io.github.rslaser.svg")

        write_internal_sha256sums(bundle_dir)

    return bundle_dir, size_report, packaged_bins


def locate_staged(stage_root: Path, version: str, target: str) -> tuple[Path, list[Path]]:
    os_name, arch, _ext, is_win = TARGET_MAP[target]
    exe_suffix = ".exe" if is_win else ""
    if os_name == "macos":
        bundle_dir = stage_root / "rslaser.app"
        bins = [bundle_dir / "Contents" / "MacOS" / f"{n}{exe_suffix}" for n in BINARIES]
    else:
        bundle_dir = stage_root / f"rslaser-{version}-{os_name}-{arch}"
        bins = [bundle_dir / f"{n}{exe_suffix}" for n in BINARIES]
    if not bundle_dir.is_dir():
        raise SystemExit(f"build_release: staged bundle not found: {bundle_dir}")
    for b in bins:
        if not b.is_file():
            raise SystemExit(f"build_release: staged binary missing: {b}")
    return bundle_dir, bins


def run_audits(packaged_bins: list[Path], prestrip_bins: list[Path]) -> dict[str, Any]:
    zero_cpp_cmd = [sys.executable, str(PACKAGING / "check_zero_cpp.py"), "--json", *[str(p) for p in packaged_bins]]
    zc = subprocess.run(zero_cpp_cmd, capture_output=True, text=True)
    if zc.returncode != 0:
        sys.stderr.write(zc.stdout + zc.stderr)
        raise SystemExit(f"build_release: check_zero_cpp.py failed ({zc.returncode})")
    zc_data = json.loads(zc.stdout)

    fma_targets = [str(p) for p in prestrip_bins if p.name.startswith(("rslaser-cli", "rslaser")) and "cardsim" not in p.name]
    fma_cmd = [sys.executable, str(PACKAGING / "check_no_fma.py"), "--json", *fma_targets]
    fm = subprocess.run(fma_cmd, capture_output=True, text=True)
    if fm.returncode != 0:
        sys.stderr.write(fm.stdout + fm.stderr)
        raise SystemExit(f"build_release: check_no_fma.py failed ({fm.returncode})")
    fm_data = json.loads(fm.stdout)
    return {"zero_cpp": zc_data, "no_fma": fm_data}


def run_smoke(packaged_bins: list[Path], expected_version: str) -> dict[str, Any]:
    by_stem = {p.stem: p for p in packaged_bins}
    gui = by_stem["rslaser"]
    cli = by_stem["rslaser-cli"]
    cardsim = by_stem["rslaser-cardsim"]

    results: dict[str, Any] = {}

    r_gui = subprocess.run([str(gui), "--smoke-test"], capture_output=True, text=True, timeout=60)
    if r_gui.returncode != 0 or "smoke-test OK" not in (r_gui.stdout + r_gui.stderr):
        raise SystemExit(
            f"build_release: rslaser --smoke-test failed (rc={r_gui.returncode}): "
            f"{r_gui.stdout}{r_gui.stderr}"
        )
    results["rslaser_smoke_test"] = r_gui.stdout.strip()

    r_ver = subprocess.run([str(cli), "--version"], capture_output=True, text=True, timeout=30)
    if r_ver.returncode != 0 or expected_version not in r_ver.stdout:
        raise SystemExit(
            f"build_release: rslaser-cli --version failed (rc={r_ver.returncode}): "
            f"{r_ver.stdout}{r_ver.stderr}"
        )
    results["rslaser_cli_version"] = r_ver.stdout.strip()

    sample = ROOT / "test-fixtures" / "files" / "sample.svg"
    if not sample.is_file():
        raise SystemExit(f"build_release: smoke sample missing: {sample}")
    r_cmp = subprocess.run(
        [str(cli), "--json", "compile", str(sample)],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if r_cmp.returncode != 0:
        raise SystemExit(
            f"build_release: rslaser-cli compile failed (rc={r_cmp.returncode}): "
            f"{r_cmp.stdout}{r_cmp.stderr}"
        )
    cmp_json = json.loads(r_cmp.stdout)
    frames = int(cmp_json.get("data", {}).get("job", {}).get("frames", 0))
    if not cmp_json.get("ok") or frames <= 0:
        raise SystemExit(f"build_release: rslaser-cli compile returned unexpected payload: {cmp_json}")
    results["rslaser_cli_compile"] = {"sample": sample.name, "frames": frames}

    r_sim = subprocess.run([str(cardsim), "--help"], capture_output=True, text=True, timeout=30)
    if r_sim.returncode != 0:
        raise SystemExit(
            f"build_release: rslaser-cardsim --help failed (rc={r_sim.returncode}): "
            f"{r_sim.stdout}{r_sim.stderr}"
        )
    results["rslaser_cardsim_help"] = "ok"
    return results


def make_archive(bundle_dir: Path, dist_dir: Path, version: str, target: str) -> Path:
    os_name, arch, ext, _is_win = TARGET_MAP[target]
    archive_path = dist_dir / f"rslaser-{version}-{os_name}-{arch}.{ext}"
    if archive_path.exists():
        archive_path.unlink()

    mtime = int(os.environ.get("SOURCE_DATE_EPOCH", "0"))
    root_name = bundle_dir.name

    if ext == "tar.gz":
        with tarfile.open(archive_path, "w:gz", format=tarfile.PAX_FORMAT) as tf:
            for p in sorted([bundle_dir, *bundle_dir.rglob("*")]):
                rel = Path(root_name) / p.relative_to(bundle_dir) if p != bundle_dir else Path(root_name)
                ti = tf.gettarinfo(str(p), arcname=rel.as_posix())
                ti.uid = 0
                ti.gid = 0
                ti.uname = ""
                ti.gname = ""
                ti.mtime = mtime
                if p.is_file() and not p.is_symlink():
                    with p.open("rb") as f:
                        tf.addfile(ti, f)
                else:
                    tf.addfile(ti)
    else:
        with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
            for p in sorted(bundle_dir.rglob("*")):
                if not p.is_file():
                    continue
                rel = (Path(root_name) / p.relative_to(bundle_dir)).as_posix()
                zi = zipfile.ZipInfo(rel)
                zi.date_time = (1980, 1, 1, 0, 0, 0)
                zi.compress_type = zipfile.ZIP_DEFLATED
                zf.writestr(zi, p.read_bytes())

    return archive_path


def write_dist_sha256sums(dist_dir: Path) -> Path:
    archives = sorted(
        p for p in dist_dir.iterdir()
        if p.is_file() and (p.name.endswith(".tar.gz") or p.name.endswith(".zip"))
    )
    lines = [f"{sha256_file(p)}  {p.name}" for p in archives]
    sums_path = dist_dir / "SHA256SUMS"
    sums_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return sums_path


def write_summary(path: Path, info: dict[str, Any]) -> None:
    lines = [
        f"## rslaser {info['version']} (`{info['target']}`)",
        "",
        f"- Archive: `{info.get('archive', '(stage-only)')}` ({info.get('archive_size_bytes', 0):,} bytes)",
        f"- SHA-256: `{info.get('archive_sha256', 'n/a')}`",
        f"- Zero-C++ audit: `{'PASS' if info.get('audits', {}).get('zero_cpp', {}).get('ok') else 'SKIP/FAIL'}`",
        f"- No-FMA audit: `{'PASS' if info.get('audits', {}).get('no_fma', {}).get('ok') else 'SKIP/FAIL'}`",
        f"- Smoke tests: `{'PASS' if info.get('smoke') else 'SKIP'}`",
        "",
    ]
    with path.open("a", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--target", default=None, help="Rust target triple (defaults to host)")
    ap.add_argument("--bin-dir", default=None, help="Directory holding compiled release binaries")
    ap.add_argument("--dist-dir", default=str(ROOT / "target" / "dist"), help="Output directory")
    ap.add_argument("--skip-strip", action="store_true", help="Do not strip staged binary copies")
    ap.add_argument("--skip-audit", action="store_true", help="Skip check_zero_cpp.py / check_no_fma.py")
    ap.add_argument("--smoke", action="store_true", help="Run smoke checks on packaged binaries")
    ap.add_argument("--stage-only", action="store_true", help="Stage bundle only (e.g. before macOS signing)")
    ap.add_argument("--skip-stage", action="store_true", help="Reuse existing staged bundle (e.g. after signing)")
    ap.add_argument("--no-archive", action="store_true", help="Skip creating the .tar.gz / .zip archive")
    ap.add_argument("--summary", default=None, help="Append Markdown summary to this file")
    args = ap.parse_args(argv)

    target = args.target or detect_host_target()
    if target not in TARGET_MAP:
        raise SystemExit(f"build_release: unsupported target triple: {target}")
    os_name, arch, _ext, is_win = TARGET_MAP[target]
    exe_suffix = ".exe" if is_win else ""
    version = read_workspace_version(ROOT / "Cargo.toml")

    if args.bin_dir:
        bin_dir = Path(args.bin_dir)
    else:
        cand = ROOT / "target" / target / "release"
        bin_dir = cand if args.target and cand.is_dir() else ROOT / "target" / "release"

    dist_dir = Path(args.dist_dir)
    stage_root = dist_dir / "stage"
    dist_dir.mkdir(parents=True, exist_ok=True)

    size_report: dict[str, dict[str, Any]] = {}
    if args.skip_stage:
        bundle_dir, packaged_bins = locate_staged(stage_root, version, target)
    else:
        bundle_dir, size_report, packaged_bins = stage_bundle(
            version=version,
            target=target,
            bin_dir=bin_dir,
            stage_root=stage_root,
            skip_strip=args.skip_strip,
        )

    prestrip_bins = [bin_dir / f"{n}{exe_suffix}" for n in BINARIES if (bin_dir / f"{n}{exe_suffix}").is_file()]
    info: dict[str, Any] = {
        "version": version,
        "target": target,
        "os": os_name,
        "arch": arch,
        "bundle_dir": str(bundle_dir),
        "binaries": size_report,
    }

    if not args.stage_only:
        if not args.skip_audit:
            info["audits"] = run_audits(packaged_bins, prestrip_bins or packaged_bins)
        if args.smoke:
            info["smoke"] = run_smoke(packaged_bins, version)
        if not args.no_archive:
            archive_path = make_archive(bundle_dir, dist_dir, version, target)
            sums_path = write_dist_sha256sums(dist_dir)
            info["archive"] = archive_path.name
            info["archive_path"] = str(archive_path)
            info["archive_size_bytes"] = archive_path.stat().st_size
            info["archive_sha256"] = sha256_file(archive_path)
            info["sha256sums"] = str(sums_path)

    (dist_dir / "build-info.json").write_text(json.dumps(info, indent=2) + "\n", encoding="utf-8")
    if args.summary:
        write_summary(Path(args.summary), info)

    print(f"build_release: staged {bundle_dir}")
    if "archive_path" in info:
        print(
            f"build_release: archive {info['archive_path']} "
            f"({info['archive_size_bytes']:,} bytes, sha256={info['archive_sha256']})"
        )
    if "smoke" in info:
        print(f"build_release: smoke OK ({info['smoke']['rslaser_smoke_test']}; compile frames={info['smoke']['rslaser_cli_compile']['frames']})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
