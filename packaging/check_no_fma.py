#!/usr/bin/env python3
"""Disassembly FMA gate for rslaser_parity_ports (x86_64 and aarch64).

Disassembles the given binaries/archives with objdump or llvm-objdump (dumpbin on
Windows) and asserts zero hardware fused multiply-add instructions
(vfmadd*, vfmsub*, vfnmadd*, vfnmsub*, fnmadd*, fnmsub*, fmadd, fmsub, fmla, fmls,
vfma*, vfms*) exist inside any `rslaser_parity_ports` function (crtmath, curvetable,
smooth, profile, planner, sampling, etc.) or any other `rslaser_*` crate function
(catching LTO-inlined parity code).

Runtime-dispatched SIMD rendering kernels outside `rslaser_*` (for example
`fearless_simd` / `vello_cpu` / `image` AVX2 paths) are reported for visibility
and do not fail the gate.

Usage:
  python3 packaging/check_no_fma.py target/release/rslaser
  python3 packaging/check_no_fma.py --require-symbols target/release/rslaser-cli target/release/rslaser
  python3 packaging/check_no_fma.py --json target/release/rslaser-cli

Exit codes:
  0: pass (zero FMA instructions in rslaser_parity_ports and all rslaser_* symbols)
  1: FMA violation detected (or --require-symbols found zero parity symbols)
  2: missing input or disassembler error
"""
from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
from collections import Counter
from pathlib import Path
from typing import Any

PARITY_MODULES = (
    "crtmath",
    "curvetable",
    "smooth",
    "profile",
    "planner",
    "sampling",
    "cpython_math",
    "circlefit",
    "manu",
    "layer",
    "chf",
    "interp",
    "spline",
    "ordering",
    "dxf_rules",
    "msvc_rand",
)

# x86 FMA3/FMA4, AArch64/ARM, and PowerPC fused multiply-add mnemonics.
FMA_MNEMONIC_RE = re.compile(
    r"^(?:"
    r"v?fn?m(?:add|sub)(?:sub|add)?[0-9a-z]*"
    r"|fn?madd[a-z0-9.]*"
    r"|fn?msub[a-z0-9.]*"
    r"|vfma[a-z0-9.]*"
    r"|vfms[a-z0-9.]*"
    r"|fmla"
    r"|fmls"
    r")$",
    re.IGNORECASE,
)

# GNU objdump / llvm-objdump symbol header: `00000000009d8080 <symbol>:`
OBJDUMP_SYM_RE = re.compile(r"^[0-9A-Fa-f]+\s+<([^>]+)>:\s*$")
# dumpbin /disasm symbol header: column-0 mangled or demangled symbol ending with `:`
DUMPBIN_SYM_RE = re.compile(r"^([^\s].*?):\s*$")
DUMPBIN_NON_SYM_PREFIXES = ("File Type", "Section contains", "Summary", "Dump of file")
DUMPBIN_INSN_RE = re.compile(r"^\s+[0-9A-Fa-f]+:\s+(?:(?:[0-9A-Fa-f]{2}\s)+\s*)?([A-Za-z][A-Za-z0-9.]*)")
PARITY_SYM_RE = re.compile(r"(?:^|[^A-Za-z0-9_])(?:20)?rslaser_parity_ports(?:$|[^A-Za-z0-9_]|[0-9])")
RSLASER_SYM_RE = re.compile(r"(?:^|\d|[^A-Za-z0-9_])rslaser_[a-z0-9_]+")
NON_PARITY_CRATE_RE = re.compile(
    r"\d+(fearless_simd|vello_cpu|vello_common|image|compiler_builtins|rustfft|realfft|tiny_skia|skrifa|nalgebra)"
)


def _is_real_symbol(name: str) -> bool:
    if not name or name.startswith("."):
        return False
    if any(name.startswith(p) for p in DUMPBIN_NON_SYM_PREFIXES):
        return False
    return True


def _is_parity_symbol(name: str) -> bool:
    return "rslaser_parity_ports" in name or bool(PARITY_SYM_RE.search(name))


RSLASER_V0_INSTANTIATOR_RE = re.compile(r"Cs[0-9A-Za-z]+_\d+rslaser_[a-z0-9_]+(?:\.llvm\.[0-9]+)?$")


def _is_rslaser_symbol(name: str) -> bool:
    if _is_parity_symbol(name):
        return True
    # Strip Rust v0's trailing instantiating-crate tag (`Cs<disambiguator>_<len>rslaser_<crate>`)
    # when checking whether the function itself is defined in an `rslaser_*` crate vs. a
    # runtime-dispatched third-party SIMD crate (e.g. `rustfft::avx` monomorphized by `rslaser_nest`).
    defining_path = RSLASER_V0_INSTANTIATOR_RE.sub("", name)
    if NON_PARITY_CRATE_RE.search(defining_path) and not RSLASER_SYM_RE.search(defining_path):
        return False
    # MSVC demangled/mangled generic instantiation of `rustfft::avx::*` / `rustfft::neon::*`.
    if ("rustfft" in name or "realfft" in name) and not RSLASER_SYM_RE.search(
        re.sub(r"<.*>", "", name)
    ):
        return False
    return bool(RSLASER_SYM_RE.search(defining_path))


def _parity_module_of(name: str) -> str | None:
    if not _is_parity_symbol(name):
        return None
    for mod in PARITY_MODULES:
        if re.search(rf"(?:{len(mod)}|::){re.escape(mod)}(?:[0-9]|::|_|$)", name):
            return mod
    return "other"


def _extract_mnemonic(line: str, is_dumpbin: bool) -> str | None:
    if is_dumpbin:
        m = DUMPBIN_INSN_RE.match(line)
        return m.group(1) if m else None
    parts = line.split("\t")
    if len(parts) >= 3 and parts[0].strip().endswith(":"):
        text = parts[2]
    elif len(parts) >= 2 and ":" in parts[0]:
        text = parts[1]
    else:
        return None
    cleaned = re.sub(r"<[^>]*>", "", text).strip()
    if not cleaned:
        return None
    return cleaned.split()[0]


def _pick_disassembler(path: Path) -> tuple[list[str], bool] | None:
    is_archive = path.suffix in (".rlib", ".a")
    is_pe = False
    if not is_archive and path.is_file():
        with path.open("rb") as f:
            is_pe = f.read(2) == b"MZ"
    candidates: list[tuple[str, list[str], bool]] = []
    if is_archive:
        # llvm-objdump handles ThinLTO bitcode members better than GNU objdump.
        candidates = [
            ("llvm-objdump", ["-d"], False),
            ("objdump", ["-d"], False),
        ]
    elif is_pe:
        # MSVC link.exe stores PE function symbols in the adjacent .pdb; only dumpbin reads it.
        candidates = [
            ("dumpbin", ["/nologo", "/disasm:nobytes"], True),
            ("llvm-objdump", ["-d"], False),
            ("objdump", ["-d"], False),
        ]
    else:
        candidates = [
            ("objdump", ["-d"], False),
            ("llvm-objdump", ["-d"], False),
            ("dumpbin", ["/nologo", "/disasm:nobytes"], True),
        ]
    for tool, args, is_dumpbin in candidates:
        exe = shutil.which(tool)
        if exe:
            return [exe, *args, str(path)], is_dumpbin
    return None


def scan_binary(path: Path, max_hits: int = 40) -> dict[str, Any]:
    picked = _pick_disassembler(path)
    if picked is None:
        return {
            "path": str(path),
            "error": "no disassembler found (need objdump, llvm-objdump, or dumpbin)",
        }
    cmd, is_dumpbin = picked
    tool_name = Path(cmd[0]).name

    proc = subprocess.Popen(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        errors="replace",
    )
    assert proc.stdout is not None and proc.stderr is not None

    current_sym = ""
    current_is_parity = False
    current_is_rslaser = False
    named_symbols = 0
    parity_symbols = 0
    rslaser_symbols = 0
    parity_modules: Counter[str] = Counter()
    parity_hits: list[dict[str, str]] = []
    rslaser_hits: list[dict[str, str]] = []
    other_fma_funcs: set[str] = set()
    other_fma_crates: Counter[str] = Counter()
    other_fma_insns = 0

    for raw in proc.stdout:
        line = raw.rstrip("\r\n")
        sym_match = DUMPBIN_SYM_RE.match(line) if is_dumpbin else OBJDUMP_SYM_RE.match(line)
        if sym_match:
            cand = sym_match.group(1)
            if _is_real_symbol(cand):
                current_sym = cand
                named_symbols += 1
                current_is_parity = _is_parity_symbol(cand)
                current_is_rslaser = current_is_parity or _is_rslaser_symbol(cand)
                if current_is_parity:
                    parity_symbols += 1
                    mod = _parity_module_of(cand)
                    if mod:
                        parity_modules[mod] += 1
                if current_is_rslaser:
                    rslaser_symbols += 1
            else:
                current_sym = ""
                current_is_parity = False
                current_is_rslaser = False
            continue

        word = _extract_mnemonic(line, is_dumpbin)
        if not word or not FMA_MNEMONIC_RE.fullmatch(word):
            continue

        if current_is_parity:
            if len(parity_hits) < max_hits:
                parity_hits.append({"symbol": current_sym, "insn": line.strip()})
        elif current_is_rslaser:
            if len(rslaser_hits) < max_hits:
                rslaser_hits.append({"symbol": current_sym, "insn": line.strip()})
        else:
            other_fma_insns += 1
            if current_sym not in other_fma_funcs:
                other_fma_funcs.add(current_sym or "<unnamed>")
                cm = NON_PARITY_CRATE_RE.search(current_sym)
                other_fma_crates[cm.group(1) if cm else "other"] += 1

    stderr_text = proc.stderr.read()
    rc = proc.wait()
    if rc != 0:
        return {
            "path": str(path),
            "tool": tool_name,
            "error": f"{tool_name} exited {rc}: {stderr_text.strip()[:400]}",
        }

    return {
        "path": str(path),
        "tool": tool_name,
        "error": None,
        "stripped": named_symbols == 0,
        "named_symbols": named_symbols,
        "parity_symbols": parity_symbols,
        "parity_modules": dict(sorted(parity_modules.items())),
        "rslaser_symbols": rslaser_symbols,
        "parity_fma_hits": parity_hits,
        "rslaser_fma_hits": rslaser_hits,
        "other_fma_functions": len(other_fma_funcs),
        "other_fma_instructions": other_fma_insns,
        "other_fma_crates": dict(sorted(other_fma_crates.items())),
        "stderr_note": stderr_text.strip()[:240] if stderr_text.strip() else None,
    }


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("targets", nargs="+", help="Binaries or archives (.rlib/.a) to disassemble")
    ap.add_argument(
        "--require-symbols",
        action="store_true",
        help="Fail if zero rslaser_parity_ports symbols are found across all targets",
    )
    ap.add_argument("--json", action="store_true", help="Emit JSON report")
    args = ap.parse_args(argv)

    missing = [t for t in args.targets if not Path(t).is_file()]
    if missing:
        print(f"check_no_fma: missing file(s): {', '.join(missing)}", file=sys.stderr)
        return 2

    reports = [scan_binary(Path(t)) for t in args.targets]
    errors = [r for r in reports if r.get("error")]
    if errors:
        for r in errors:
            print(f"check_no_fma: error scanning {r['path']}: {r['error']}", file=sys.stderr)
        return 2

    total_parity_syms = sum(r["parity_symbols"] for r in reports)
    total_parity_hits = sum(len(r["parity_fma_hits"]) for r in reports)
    total_rslaser_hits = sum(len(r["rslaser_fma_hits"]) for r in reports)
    failed = total_parity_hits > 0 or total_rslaser_hits > 0
    if args.require_symbols and total_parity_syms == 0:
        failed = True

    if args.json:
        print(
            json.dumps(
                {
                    "ok": not failed,
                    "require_symbols": args.require_symbols,
                    "total_parity_symbols": total_parity_syms,
                    "reports": reports,
                },
                indent=2,
            )
        )
        return 1 if failed else 0

    for r in reports:
        bad = bool(r["parity_fma_hits"] or r["rslaser_fma_hits"])
        status = "FAIL" if bad else "OK"
        mods = ", ".join(f"{k}:{v}" for k, v in r["parity_modules"].items()) or "none"
        print(
            f"[{status}] {r['path']} ({r['tool']}) "
            f"named_syms={r['named_symbols']} parity_syms={r['parity_symbols']} ({mods}) "
            f"rslaser_syms={r['rslaser_symbols']} "
            f"parity_fma={len(r['parity_fma_hits'])} rslaser_fma={len(r['rslaser_fma_hits'])}"
        )
        if r["stripped"]:
            print("  note: binary has no symbol table (stripped); run on unstripped build for per-function coverage")
        elif r["parity_symbols"] == 0:
            print("  note: 0 rslaser_parity_ports symbols retained in this binary (DCE/LTO or crate not linked here)")
        if r["other_fma_instructions"] > 0:
            crates = ", ".join(f"{k}:{v}" for k, v in r["other_fma_crates"].items())
            print(
                f"  info: {r['other_fma_instructions']} FMA insn(s) in {r['other_fma_functions']} "
                f"non-rslaser runtime-dispatched function(s) ({crates})"
            )
        for hit in r["parity_fma_hits"][:15]:
            print(f"  PARITY FMA VIOLATION in {hit['symbol']}: {hit['insn']}")
        for hit in r["rslaser_fma_hits"][:15]:
            print(f"  RSLASER FMA VIOLATION in {hit['symbol']}: {hit['insn']}")

    if args.require_symbols and total_parity_syms == 0:
        print(
            "check_no_fma: FAILED — --require-symbols set but 0 rslaser_parity_ports symbols were inspected",
            file=sys.stderr,
        )
        return 1
    if total_parity_hits > 0 or total_rslaser_hits > 0:
        print("check_no_fma: FAILED — hardware FMA instructions detected in rslaser code", file=sys.stderr)
        return 1

    print(
        f"check_no_fma: PASSED (0 FMA in {total_parity_syms} parity symbol(s) "
        f"and {sum(r['rslaser_symbols'] for r in reports)} rslaser symbol(s))"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
