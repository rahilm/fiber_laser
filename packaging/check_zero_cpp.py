#!/usr/bin/env python3
"""Cross-platform zero-C++ binary and lockfile gate for the pure-Rust rslaser workspace.

Verifies that release binaries contain zero C++ runtime library dependencies
(libstdc++, libc++, libc++abi, libsupc++, msvcp140, vcruntime140_1, concrt140),
zero C++ runtime/exception symbols (__gxx_personality_v0, __cxa_throw, _ZSt*,
_CxxThrowException, __CxxFrameHandler*), and that Cargo.lock contains zero banned
C++ / OpenSSL / native-tls wrapper crates.

Platform inspectors:
  - Linux ELF:   readelf -d, readelf --dyn-syms, ldd, nm
  - macOS Mach-O: otool -L, nm -u / llvm-nm -u
  - Windows PE:  llvm-readobj --coff-imports --needed-libs, dumpbin /dependents /imports

Usage:
  python3 packaging/check_zero_cpp.py target/release/rslaser target/release/rslaser-cli target/release/rslaser-cardsim
  python3 packaging/check_zero_cpp.py --json --lockfile Cargo.lock target/release/rslaser

Exit codes:
  0: pass (zero C++ dependencies, symbols, or banned crates)
  1: violation detected
  2: missing input or inspector error
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

# Kept in sync with deny.toml [bans].deny.
BANNED_CRATES = frozenset({
    "geos",
    "geos-sys",
    "clipper2-sys",
    "clipper-sys",
    "harfbuzz-sys",
    "harfbuzz_rs",
    "ruckig-sys",
    "cxx",
    "cxx-build",
    "cpp",
    "cpp_build",
    "aws-lc-sys",
    "aws-lc-rs",
    "openssl",
    "openssl-sys",
    "openssl-src",
    "boring",
    "boring-sys",
    "libressl-pnacl-sys",
    "native-tls",
    "native-tls-sys",
    "bzip2-sys",
    "zstd-sys",
})

# Matches C++ runtime shared libraries while permitting pure C/system runtimes
# (libc, libm, libgcc_s, libSystem.B, ucrtbase, msvcrt, vcruntime140.dll).
BANNED_LIB_RE = re.compile(
    r"(?:^|[\\/])(?:"
    r"libstdc\+\+"
    r"|libc\+\+(?:abi)?"
    r"|libsupc\+\+"
    r"|msvcp\d+(?:_\d+|_atomic_wait|_codecvt_ids)?"
    r"|vcruntime140_1"
    r"|concrt140"
    r")(?:\.so(?:\.\d+)*|\.dylib|\.dll|$)",
    re.IGNORECASE,
)

BANNED_SYM_RE = re.compile(
    r"^_?(?:"
    r"__gxx_personality_(?:v0|sj0|seh0)"
    r"|__cxa_(?:throw|rethrow|begin_catch|end_catch|allocate_exception|free_exception|pure_virtual|guard_acquire)"
    r"|__std_terminate"
    r"|_CxxThrowException"
    r"|__CxxFrameHandler[34]?"
    r"|_ZSt[0-9A-Za-z_]+"
    r")(?:@.*)?$"
)

# On Windows x86_64-pc-windows-msvc with `panic = "unwind"`, Rust's own `std`
# `panic_unwind` (library/panic_unwind/src/seh.rs) implements Rust panic stack
# unwinding via SEH `_CxxThrowException` + `__CxxFrameHandler3` from pure-C
# `VCRUNTIME140.dll` (zero `msvcp140.dll` C++ stdlib). Actual MSVC C++ code
# pulls in `msvcp140*.dll`, `vcruntime140_1.dll` (`__CxxFrameHandler4`), or
# `__std_terminate` / `std::` symbols.
PE_RUST_SEH_UNWIND_SYMS = frozenset({"_CxxThrowException", "__CxxFrameHandler3"})


def detect_format(path: Path) -> str:
    with path.open("rb") as f:
        magic = f.read(4)
    if magic.startswith(b"\x7fELF"):
        return "elf"
    if magic in (
        b"\xfe\xed\xfa\xce",
        b"\xce\xfa\xed\xfe",
        b"\xfe\xed\xfa\xcf",
        b"\xcf\xfa\xed\xfe",
        b"\xca\xfe\xba\xbe",
        b"\xbe\xba\xfe\xca",
    ):
        return "macho"
    if magic.startswith(b"MZ"):
        return "pe"
    return "unknown"


def _run(cmd: list[str]) -> subprocess.CompletedProcess[str] | None:
    if shutil.which(cmd[0]) is None:
        return None
    return subprocess.run(cmd, capture_output=True, text=True, errors="replace")


def _extract_elf(path: Path) -> tuple[list[str], list[str], list[str]]:
    libs: list[str] = []
    symbols: list[str] = []
    tools_used: list[str] = []

    res = _run(["readelf", "-d", "-W", str(path)])
    if res is not None and res.returncode == 0:
        tools_used.append("readelf -d")
        for m in re.finditer(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]", res.stdout):
            libs.append(m.group(1))

    ldd = _run(["ldd", str(path)])
    if ldd is not None and ldd.returncode == 0:
        tools_used.append("ldd")
        for line in ldd.stdout.splitlines():
            s = line.strip()
            if not s or "not a dynamic executable" in s or "statically linked" in s:
                continue
            name = s.split("=>", 1)[0].strip().split()[0]
            if name and name not in libs:
                libs.append(name)

    dynsyms = _run(["readelf", "--dyn-syms", "-W", str(path)])
    if dynsyms is not None and dynsyms.returncode == 0:
        tools_used.append("readelf --dyn-syms")
        for line in dynsyms.stdout.splitlines():
            parts = line.split()
            if len(parts) >= 8 and parts[0].endswith(":"):
                symbols.append(parts[7])

    nm = _run(["nm", str(path)])
    if nm is None:
        nm = _run(["llvm-nm", str(path)])
    if nm is not None and nm.returncode == 0:
        tools_used.append("nm")
        for line in nm.stdout.splitlines():
            parts = line.split()
            if parts:
                symbols.append(parts[-1])

    return libs, symbols, tools_used


def _extract_macho(path: Path) -> tuple[list[str], list[str], list[str]]:
    libs: list[str] = []
    symbols: list[str] = []
    tools_used: list[str] = []

    otool = _run(["otool", "-L", str(path)])
    if otool is not None and otool.returncode == 0:
        tools_used.append("otool -L")
        for line in otool.stdout.splitlines()[1:]:
            s = line.strip()
            if s:
                libs.append(s.split(" (", 1)[0].strip())

    nm = _run(["nm", "-u", str(path)])
    if nm is None:
        nm = _run(["llvm-nm", "-u", str(path)])
    if nm is not None and nm.returncode == 0:
        tools_used.append("nm -u")
        for line in nm.stdout.splitlines():
            tok = line.strip().split()[-1] if line.strip() else ""
            if tok:
                symbols.append(tok)

    return libs, symbols, tools_used


def _extract_pe(path: Path) -> tuple[list[str], list[str], list[str]]:
    libs: list[str] = []
    symbols: list[str] = []
    tools_used: list[str] = []

    llvm_ro = _run(["llvm-readobj", "--coff-imports", "--needed-libs", str(path)])
    if llvm_ro is not None and llvm_ro.returncode == 0:
        tools_used.append("llvm-readobj")
        for line in llvm_ro.stdout.splitlines():
            s = line.strip()
            m_lib = re.match(r"Name:\s+(.+\.dll)$", s, re.IGNORECASE)
            if m_lib:
                libs.append(m_lib.group(1))
                continue
            m_sym = re.match(r"Symbol:\s+(\S+)", s)
            if m_sym:
                symbols.append(m_sym.group(1))
            elif s.endswith(".dll") or s.endswith(".DLL"):
                libs.append(s.strip(" ,"))

    if not libs:
        dumpbin = _run(["dumpbin", "/nologo", "/dependents", str(path)])
        if dumpbin is not None and dumpbin.returncode == 0:
            tools_used.append("dumpbin /dependents")
            for line in dumpbin.stdout.splitlines():
                s = line.strip()
                if s.lower().endswith(".dll"):
                    libs.append(s)

    if not symbols:
        dumpbin_imp = _run(["dumpbin", "/nologo", "/imports", str(path)])
        if dumpbin_imp is not None and dumpbin_imp.returncode == 0:
            tools_used.append("dumpbin /imports")
            for line in dumpbin_imp.stdout.splitlines():
                m = re.match(r"^\s+[0-9A-Fa-f]+\s+(\S+)$", line)
                if m:
                    symbols.append(m.group(1))

    return libs, symbols, tools_used


def inspect_binary(path: Path) -> dict[str, Any]:
    fmt = detect_format(path)
    if fmt == "elf":
        libs, symbols, tools_used = _extract_elf(path)
    elif fmt == "macho":
        libs, symbols, tools_used = _extract_macho(path)
    elif fmt == "pe":
        libs, symbols, tools_used = _extract_pe(path)
    else:
        return {
            "path": str(path),
            "format": fmt,
            "tools": [],
            "libraries": [],
            "banned_libraries": [],
            "banned_symbols": [],
            "error": f"unsupported or unknown binary format: {fmt}",
        }

    if not tools_used:
        return {
            "path": str(path),
            "format": fmt,
            "tools": [],
            "libraries": [],
            "banned_libraries": [],
            "banned_symbols": [],
            "error": f"no suitable binary inspector found for format '{fmt}'",
        }

    unique_libs = list(dict.fromkeys(libs))
    banned_libs = [lib for lib in unique_libs if BANNED_LIB_RE.search(lib)]
    banned_syms = sorted({
        sym for sym in symbols
        if BANNED_SYM_RE.match(sym)
        and not (fmt == "pe" and sym in PE_RUST_SEH_UNWIND_SYMS)
    })

    return {
        "path": str(path),
        "format": fmt,
        "tools": tools_used,
        "libraries": unique_libs,
        "symbol_count": len(symbols),
        "banned_libraries": banned_libs,
        "banned_symbols": banned_syms,
        "error": None,
    }


def scan_cargo_lock(lock_path: Path) -> dict[str, Any]:
    names: list[tuple[str, str]] = []
    try:
        import tomllib  # Python 3.11+

        with lock_path.open("rb") as f:
            data = tomllib.load(f)
        for pkg in data.get("package", []):
            name = pkg.get("name", "")
            ver = pkg.get("version", "")
            if name:
                names.append((name, ver))
    except ModuleNotFoundError:
        text = lock_path.read_text(encoding="utf-8")
        cur_name = ""
        for line in text.splitlines():
            m_name = re.match(r'^name\s*=\s*"([^"]+)"', line.strip())
            if m_name:
                cur_name = m_name.group(1)
                continue
            m_ver = re.match(r'^version\s*=\s*"([^"]+)"', line.strip())
            if m_ver and cur_name:
                names.append((cur_name, m_ver.group(1)))
                cur_name = ""

    banned_found = sorted({f"{n} {v}".strip() for n, v in names if n in BANNED_CRATES})
    return {
        "path": str(lock_path),
        "package_count": len(names),
        "banned_crates": banned_found,
    }


def main(argv: list[str] | None = None) -> int:
    repo_root = Path(__file__).resolve().parents[1]
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("binaries", nargs="+", help="Binary executables or libraries to inspect")
    ap.add_argument(
        "--lockfile",
        default=str(repo_root / "Cargo.lock"),
        help="Path to Cargo.lock to scan against banned C++/OpenSSL crates",
    )
    ap.add_argument("--no-lockfile", action="store_true", help="Skip Cargo.lock scan")
    ap.add_argument("--json", action="store_true", help="Emit JSON report")
    args = ap.parse_args(argv)

    missing = [b for b in args.binaries if not Path(b).is_file()]
    if missing:
        print(f"check_zero_cpp: missing binary file(s): {', '.join(missing)}", file=sys.stderr)
        return 2

    bin_reports = [inspect_binary(Path(b)) for b in args.binaries]
    inspector_errors = [r for r in bin_reports if r["error"]]
    if inspector_errors:
        for r in inspector_errors:
            print(f"check_zero_cpp: error inspecting {r['path']}: {r['error']}", file=sys.stderr)
        return 2

    lock_report: dict[str, Any] | None = None
    if not args.no_lockfile:
        lock_path = Path(args.lockfile)
        if not lock_path.is_file():
            print(f"check_zero_cpp: Cargo.lock not found: {lock_path}", file=sys.stderr)
            return 2
        lock_report = scan_cargo_lock(lock_path)

    violations = False
    for r in bin_reports:
        if r["banned_libraries"] or r["banned_symbols"]:
            violations = True
    if lock_report and lock_report["banned_crates"]:
        violations = True

    if args.json:
        print(
            json.dumps(
                {
                    "ok": not violations,
                    "binaries": bin_reports,
                    "cargo_lock": lock_report,
                },
                indent=2,
            )
        )
        return 1 if violations else 0

    for r in bin_reports:
        status = "FAIL" if (r["banned_libraries"] or r["banned_symbols"]) else "OK"
        libs_display = ", ".join(r["libraries"]) if r["libraries"] else "(none / static)"
        print(
            f"[{status}] {r['path']} ({r['format']}, {', '.join(r['tools'])}) "
            f"needed=[{libs_display}] symbols_scanned={r['symbol_count']}"
        )
        if r["banned_libraries"]:
            print(f"  BANNED C++ RUNTIME LIBRARIES: {', '.join(r['banned_libraries'])}")
        if r["banned_symbols"]:
            preview = ", ".join(r["banned_symbols"][:20])
            print(f"  BANNED C++ RUNTIME SYMBOLS ({len(r['banned_symbols'])}): {preview}")

    if lock_report is not None:
        status = "FAIL" if lock_report["banned_crates"] else "OK"
        print(
            f"[{status}] {lock_report['path']} "
            f"({lock_report['package_count']} packages, {len(lock_report['banned_crates'])} banned)"
        )
        if lock_report["banned_crates"]:
            print(f"  BANNED CRATES: {', '.join(lock_report['banned_crates'])}")

    if violations:
        print("check_zero_cpp: FAILED — C++ runtime or banned crate detected", file=sys.stderr)
        return 1

    print("check_zero_cpp: PASSED (100% C++-free)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
