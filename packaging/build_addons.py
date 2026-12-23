#!/usr/bin/env python3
"""Cross-platform builder, auditor, packer, and indexer for standalone rslaser add-ons.

Runs Cargo directly via subprocess (no bash wrapper needed on Windows, avoiding
Git Bash's `/usr/bin/link.exe` shadowing MSVC `link.exe`).

Modes:
  - ci:             test + build Onshape (wasm32), box-maker (wasm32), & Gamepad (native),
                    build rsplugin-packer, zero-C++ check Gamepad, pack/verify all three,
                    generate rslaser-plugin-index.json + SHA256SUMS, optionally write
                    RSLASER_PREBUILT_ADDON_REPO to $GITHUB_ENV.
  - release-native: build + zero-C++ check + pack/verify Gamepad native-IPC .rsplugin.
  - release-wasm:   build + pack/verify box-maker and Onshape wasm32 .rsplugin bundles.
"""
from __future__ import annotations

import argparse
import os
import platform
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PACKAGING = Path(__file__).resolve().parent

TARGET_PLATFORM = {
    "x86_64-unknown-linux-gnu": ("linux-x86_64", ""),
    "aarch64-unknown-linux-gnu": ("linux-aarch64", ""),
    "x86_64-pc-windows-msvc": ("windows-x86_64", ".exe"),
    "aarch64-apple-darwin": ("macos-aarch64", ""),
    "x86_64-apple-darwin": ("macos-x86_64", ""),
}


def detect_host_target() -> str:
    sys_name = platform.system().lower()
    mach = platform.machine().lower()
    if mach in ("amd64", "x86_64"):
        arch = "x86_64"
    elif mach in ("arm64", "aarch64"):
        arch = "aarch64"
    else:
        raise SystemExit(f"build_addons: unsupported architecture: {mach}")
    if sys_name == "linux":
        return f"{arch}-unknown-linux-gnu"
    if sys_name == "windows":
        return f"{arch}-pc-windows-msvc"
    if sys_name == "darwin":
        return f"{arch}-apple-darwin"
    raise SystemExit(f"build_addons: unsupported OS: {sys_name}")


def read_plugin_version(manifest_path: Path) -> str:
    with manifest_path.open("rb") as f:
        data = tomllib.load(f)
    version = data.get("plugin", {}).get("version")
    if not isinstance(version, str) or not version.strip():
        raise SystemExit(f"build_addons: missing [plugin].version in {manifest_path}")
    return version.strip()


def run(cmd: list[str], *, env: dict[str, str] | None = None) -> None:
    print("+", " ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=ROOT, env=env, check=True)


def run_ci(target: str, out_dir: Path, cargo_env: dict[str, str], write_github_env: bool) -> None:
    plat, ext = TARGET_PLATFORM[target]
    packer = ROOT / "sdk" / "rsplugin-packer" / "target" / "release" / f"rsplugin-packer{ext}"
    gamepad_bin = (
        ROOT
        / "plugins"
        / "rslaser-gamepad"
        / "target"
        / target
        / "release"
        / f"rslaser-gamepad-addon{ext}"
    )

    run(["cargo", "test", "--manifest-path", "plugins/rslaser-onshape/Cargo.toml"], env=cargo_env)
    run(["cargo", "test", "--manifest-path", "plugins/rslaser-gamepad/Cargo.toml"], env=cargo_env)
    run(
        [
            "cargo",
            "build",
            "--manifest-path",
            "sdk/rslaser-plugin-template/Cargo.toml",
            "--target",
            "wasm32-unknown-unknown",
            "--release",
        ],
        env=cargo_env,
    )
    run(
        [
            "cargo",
            "build",
            "--manifest-path",
            "plugins/rslaser-onshape/Cargo.toml",
            "--target",
            "wasm32-unknown-unknown",
            "--release",
        ],
        env=cargo_env,
    )
    run(
        [
            "cargo",
            "build",
            "--manifest-path",
            "plugins/rslaser-gamepad/Cargo.toml",
            "--release",
            "--target",
            target,
        ],
        env=cargo_env,
    )
    run(
        [
            "cargo",
            "build",
            "--manifest-path",
            "sdk/rsplugin-packer/Cargo.toml",
            "--release",
        ],
        env=cargo_env,
    )

    run(
        [
            sys.executable,
            str(PACKAGING / "check_zero_cpp.py"),
            "--lockfile",
            "plugins/rslaser-gamepad/Cargo.lock",
            str(gamepad_bin),
        ]
    )

    out_dir.mkdir(parents=True, exist_ok=True)
    box_ver = read_plugin_version(ROOT / "sdk" / "rslaser-plugin-template" / "rslaser-plugin.toml")
    onshape_ver = read_plugin_version(ROOT / "plugins" / "rslaser-onshape" / "rslaser-plugin.toml")
    gamepad_ver = read_plugin_version(ROOT / "plugins" / "rslaser-gamepad" / "rslaser-plugin.toml")
    box_pkg = out_dir / f"rslaser-box-maker-{box_ver}.rsplugin"
    onshape_pkg = out_dir / f"rslaser-onshape-{onshape_ver}.rsplugin"
    gamepad_pkg = out_dir / f"rslaser-gamepad-{gamepad_ver}-{plat}.rsplugin"

    run(
        [
            str(packer),
            "pack",
            "--manifest",
            "sdk/rslaser-plugin-template/rslaser-plugin.toml",
            "--wasm",
            "sdk/rslaser-plugin-template/target/wasm32-unknown-unknown/release/box_maker.wasm",
            "--wit",
            "wit/rslaser-plugin.wit",
            "--icon",
            "sdk/rslaser-plugin-template/icon.svg",
            "--output",
            str(box_pkg),
        ]
    )
    run([str(packer), "verify", str(box_pkg)])

    run(
        [
            str(packer),
            "pack",
            "--manifest",
            "plugins/rslaser-onshape/rslaser-plugin.toml",
            "--wasm",
            "plugins/rslaser-onshape/target/wasm32-unknown-unknown/release/onshape.wasm",
            "--wit",
            "wit/rslaser-plugin.wit",
            "--icon",
            "plugins/rslaser-onshape/icon.svg",
            "--output",
            str(onshape_pkg),
        ]
    )
    run([str(packer), "verify", str(onshape_pkg)])

    run(
        [
            str(packer),
            "pack-native",
            "--manifest",
            "plugins/rslaser-gamepad/rslaser-plugin.toml",
            "--binary",
            str(gamepad_bin),
            "--entry-name",
            f"rslaser-gamepad-addon{ext}",
            "--platform",
            plat,
            "--icon",
            "plugins/rslaser-gamepad/icon.svg",
            "--output",
            str(gamepad_pkg),
        ]
    )
    run([str(packer), "verify", str(gamepad_pkg)])

    run(
        [
            str(packer),
            "index",
            str(box_pkg),
            str(onshape_pkg),
            str(gamepad_pkg),
            "--output",
            str(out_dir / "rslaser-plugin-index.json"),
            "--sha256sums",
            str(out_dir / "SHA256SUMS"),
            "--name",
            "rslaser CI Add-on Repository",
            "--license",
            "MIT",
        ]
    )

    if write_github_env:
        gh_env = os.environ.get("GITHUB_ENV")
        if not gh_env:
            raise SystemExit("build_addons: --github-env requested but GITHUB_ENV is not set")
        with open(gh_env, "a", encoding="utf-8") as f:
            f.write(f"RSLASER_PREBUILT_ADDON_REPO={out_dir}\n")


def run_release_native(target: str, out_dir: Path, cargo_env: dict[str, str]) -> None:
    plat, ext = TARGET_PLATFORM[target]
    packer = ROOT / "sdk" / "rsplugin-packer" / "target" / "release" / f"rsplugin-packer{ext}"
    gamepad_bin = (
        ROOT
        / "plugins"
        / "rslaser-gamepad"
        / "target"
        / target
        / "release"
        / f"rslaser-gamepad-addon{ext}"
    )

    run(
        [
            "cargo",
            "build",
            "--manifest-path",
            "plugins/rslaser-gamepad/Cargo.toml",
            "--release",
            "--target",
            target,
        ],
        env=cargo_env,
    )
    run(
        [
            "cargo",
            "build",
            "--manifest-path",
            "sdk/rsplugin-packer/Cargo.toml",
            "--release",
        ],
        env=cargo_env,
    )
    run(
        [
            sys.executable,
            str(PACKAGING / "check_zero_cpp.py"),
            "--lockfile",
            "plugins/rslaser-gamepad/Cargo.lock",
            str(gamepad_bin),
        ]
    )

    out_dir.mkdir(parents=True, exist_ok=True)
    gamepad_ver = read_plugin_version(ROOT / "plugins" / "rslaser-gamepad" / "rslaser-plugin.toml")
    gamepad_pkg = out_dir / f"rslaser-gamepad-{gamepad_ver}-{plat}.rsplugin"
    run(
        [
            str(packer),
            "pack-native",
            "--manifest",
            "plugins/rslaser-gamepad/rslaser-plugin.toml",
            "--binary",
            str(gamepad_bin),
            "--entry-name",
            f"rslaser-gamepad-addon{ext}",
            "--platform",
            plat,
            "--icon",
            "plugins/rslaser-gamepad/icon.svg",
            "--output",
            str(gamepad_pkg),
        ]
    )
    run([str(packer), "verify", str(gamepad_pkg)])


def run_release_wasm(target: str, out_dir: Path, cargo_env: dict[str, str]) -> None:
    _plat, ext = TARGET_PLATFORM[target]
    packer = ROOT / "sdk" / "rsplugin-packer" / "target" / "release" / f"rsplugin-packer{ext}"

    run(
        [
            "cargo",
            "build",
            "--manifest-path",
            "sdk/rslaser-plugin-template/Cargo.toml",
            "--target",
            "wasm32-unknown-unknown",
            "--release",
        ],
        env=cargo_env,
    )
    run(
        [
            "cargo",
            "build",
            "--manifest-path",
            "plugins/rslaser-onshape/Cargo.toml",
            "--target",
            "wasm32-unknown-unknown",
            "--release",
        ],
        env=cargo_env,
    )
    run(
        [
            "cargo",
            "build",
            "--manifest-path",
            "sdk/rsplugin-packer/Cargo.toml",
            "--release",
        ],
        env=cargo_env,
    )

    out_dir.mkdir(parents=True, exist_ok=True)
    box_ver = read_plugin_version(ROOT / "sdk" / "rslaser-plugin-template" / "rslaser-plugin.toml")
    onshape_ver = read_plugin_version(ROOT / "plugins" / "rslaser-onshape" / "rslaser-plugin.toml")
    box_pkg = out_dir / f"rslaser-box-maker-{box_ver}.rsplugin"
    onshape_pkg = out_dir / f"rslaser-onshape-{onshape_ver}.rsplugin"

    run(
        [
            str(packer),
            "pack",
            "--manifest",
            "sdk/rslaser-plugin-template/rslaser-plugin.toml",
            "--wasm",
            "sdk/rslaser-plugin-template/target/wasm32-unknown-unknown/release/box_maker.wasm",
            "--wit",
            "wit/rslaser-plugin.wit",
            "--icon",
            "sdk/rslaser-plugin-template/icon.svg",
            "--output",
            str(box_pkg),
        ]
    )
    run([str(packer), "verify", str(box_pkg)])

    run(
        [
            str(packer),
            "pack",
            "--manifest",
            "plugins/rslaser-onshape/rslaser-plugin.toml",
            "--wasm",
            "plugins/rslaser-onshape/target/wasm32-unknown-unknown/release/onshape.wasm",
            "--wit",
            "wit/rslaser-plugin.wit",
            "--icon",
            "plugins/rslaser-onshape/icon.svg",
            "--output",
            str(onshape_pkg),
        ]
    )
    run([str(packer), "verify", str(onshape_pkg)])


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--target", default=None, help="Rust target triple (defaults to host)")
    ap.add_argument(
        "--mode",
        choices=("ci", "release-native", "release-wasm"),
        required=True,
        help="Add-on build mode",
    )
    ap.add_argument("--out-dir", default=None, help="Output directory for .rsplugin artifacts")
    ap.add_argument(
        "--github-env",
        action="store_true",
        help="Append RSLASER_PREBUILT_ADDON_REPO=<out-dir> to GITHUB_ENV (ci mode)",
    )
    ap.add_argument(
        "--deny-warnings",
        action="store_true",
        help="Set RUSTFLAGS='-D warnings' for Cargo commands",
    )
    args = ap.parse_args(argv)

    target = args.target or detect_host_target()
    if target not in TARGET_PLATFORM:
        raise SystemExit(f"build_addons: unsupported target triple: {target}")

    cargo_env = os.environ.copy()
    if args.deny_warnings:
        existing = cargo_env.get("RUSTFLAGS", "").strip()
        cargo_env["RUSTFLAGS"] = f"{existing} -D warnings".strip() if existing else "-D warnings"

    if args.out_dir:
        out_dir = Path(args.out_dir)
    elif args.mode == "ci":
        runner_tmp = os.environ.get("RUNNER_TEMP")
        base = Path(runner_tmp) if runner_tmp else ROOT / "target"
        out_dir = base / "rslaser-addon-repo"
    elif args.mode == "release-native":
        out_dir = ROOT / "target" / "dist" / "addons"
    else:
        out_dir = ROOT / "target" / "dist" / "sdk"

    if args.mode == "ci":
        run_ci(target, out_dir, cargo_env, args.github_env)
    elif args.mode == "release-native":
        run_release_native(target, out_dir, cargo_env)
    else:
        run_release_wasm(target, out_dir, cargo_env)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
