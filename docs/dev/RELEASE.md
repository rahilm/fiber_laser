# Release

## Version

The version is `[project] version` in `pyproject.toml`, a [PEP 440](https://peps.python.org/pep-0440/)
version: release candidates are `0.1.0rc1`, `0.1.0rc2`, ..., the release `0.1.0` (wheels and
bundles carry it in their names, e.g. `rslaser-0.1.0rc1-cp312-...whl`). Tag releases on the
main branch after the contract in [Testing](TESTING.md) is green on CI: `vX.Y.Z` for a
release, `vX.Y.Z-rcN` for a release candidate (version `X.Y.ZrcN`). Bump the version (and
`__version__` in `rslaser/__init__.py`, which plugins' `rslaser` ranges are checked against; a test
keeps the two equal) and move
the "Unreleased" entries of [CHANGELOG.md](../../CHANGELOG.md) under the new version (Keep a
Changelog) in the same commit; `uv lock` updates the lock's own entry.

## Packages

* **Wheels:** platform wheels with the C emitter kernel (`rslaser._native._emitter`,
  [NATIVE_KERNEL.md](NATIVE_KERNEL.md)), built by cibuildwheel in the `wheels` job of
  `.github/workflows/package.yml` (`[tool.cibuildwheel]` in pyproject.toml): CPython 3.12,
  3.13 and 3.14 on manylinux x86_64 / aarch64, Windows AMD64, macOS arm64 (Apple silicon only; there is
  no Intel macOS build). Each wheel is installed in a clean environment and must report the
  kernel active after its self-check (`python -m rslaser._native --require`), and its machine
  code must hold no fused multiply-add (`tools/build_native.py --check --installed`). The
  Linux wheels are built in the manylinux_2_28 container and tested on the Ubuntu 24.04 runner
  (PySide6 6.12 needs glibc 2.34 / 2.39, which the build container does not have). Locally: `RSLASER_BUILD_NATIVE=1 uv build` (one wheel
  for the running interpreter and platform). The `build_py` hook (`tools/help_build.py`, named
  in `[tool.setuptools.cmdclass]`) copies the help documents into the wheel as
  `rslaser/help/docs`.
* **Build identity:** the version is the package metadata; the commit is generated at build
  time into `rslaser/_build_info.py` (`COMMIT`, `DIRTY`; ignored by git, never committed) by the
  `build_py` hook (wheel: `git describe` of the checkout), the `sdist` hook (written into the
  sdist and kept by a wheel built from it) and `packaging/build.py` (the bundle). CI writes it
  before cibuildwheel (`python tools/help_build.py --build-info rslaser/_build_info.py`), so the
  Linux build container needs no working git. A checkout asks git itself at run time; otherwise
  it is "unknown" (`rslaser._buildid`). It shows in About, in the first line of `rslaser.log` (and
  the `session` audit event), in the diagnostic bundle and in `build-info.json`.
* **sdist:** `uv build --sdist`; `MANIFEST.in` puts `docs/`, `setup.py` and the kernel's C
  source into it. Installed without a C compiler it gives rslaser without the kernel (the Python
  port runs; checked by the `sdist` job with `CC=/bin/false`).
* **One-folder bundles** for Windows, macOS and Linux: PyInstaller, see
  [packaging/README.md](../../packaging/README.md), job `bundle` of package.yml. The bundle
  carries the C kernel (built with `RSLASER_BUILD_NATIVE=1`), the help documents
  (`bundle_config.help_datas`), the icons, the catalogue, the parameter registry and the
  bundled fonts; `--bundle-check` verifies them in the frozen program, with
  `RSLASER_NATIVE=1` in the smoke test so a bundle whose kernel is missing or fails its
  self-check is refused.
  In a bundle, the optional backends it ships (listed in `rslaser/bundle_manifest.json`, which
  the spec writes) are required too, and each one must solve a small problem: OR-Tools (sort
  mode 20, through the app's own `shortest_path_ortools`), spyrrow, Ruckig, hidapi and pyserial.
  svgelements and the bundled cutting-text fonts are always checked. A missing `ortools.dll`
  now fails the smoke test instead of falling back silently.
* **Signing:** `sign_windows.ps1` / `sign_macos.sh` run only when their secrets are configured
  (`HAVE_WIN_SIGNING`, `HAVE_MAC_SIGNING`); without them the steps are skipped and the
  artifacts are unsigned. Wheels are not signed.

All of these are uploaded as workflow artifacts (14 days): `wheels-<runner>`, `sdist`,
`rslaser-<OS>` (archive + `build-info.json`). Publishing to PyPI is not automated.

## Bundle size

Uncompressed folder and archive size. "Before" is Package run 39318015663 (main @ ae49e02),
measured in the second review. "After" is Package run 39344495395 (main, Review 2 packaging
fixes), from the bundle jobs' logs and the uploaded artifact sizes.

| OS | before | after | change |
|---|---|---|---|
| Linux x86_64 | 360.8 MB, 142.2 MB `.tar.gz`, 863 entries | 276.3 MB, 105.1 MB `.tar.gz` | -23 % folder, -26 % archive (wheel-vendored `*.libs` stay unstripped) |
| Windows amd64 | 195.6 MB, 88.5 MB `.zip`, 570 entries | 213.1 MB, 88.3 MB `.zip` | +9 %: -55 MB of trims, +73 MB for OR-Tools' DLLs, which were missing before |
| macOS arm64 | 203.1 MB, 83.5 MB `.tar.gz`, 1029 entries | 187.2 MB, 77.7 MB `.tar.gz` | -8 % |

What was removed and why (`packaging/bundle_config.py` has the rules and the reasons):

* all OSes: Qt's own translations except the nine `qtbase_*.qm` of the languages rslaser offers
  (`QT_KEEP_TRANSLATIONS`; `rslaser.ui.i18n.install_qt_translations` loads them for Qt's own
  buttons and dialogs); the TUIO/VNC plugins (QtNetwork itself is shipped again, for the
  single-instance socket); the QtDBus binding (on Linux `libQt6DBus`
  itself stays, because `libQt6Gui` links it); the Qt image formats nothing reads through Qt
  (TIFF, WebP, TGA, WBMP; raster import goes through Pillow); Pillow's AVIF codec (5-8 MB; not
  an engrave input format).
* Windows: `opengl32sw.dll` (20.6 MB). This is Qt's Mesa llvmpipe software OpenGL, which Qt
  loads only when the app creates an OpenGL context and the driver has no OpenGL 2. rslaser
  paints with the raster engine (QPainter on QGraphicsView/QImage, no OpenGL viewport) and the
  QtOpenGL bindings are excluded, so it never creates a context, with or without a GPU driver.
  Also removed: PySide6's `libcrypto-3-x64.dll`/`libssl-3-x64.dll` (8.5 MB, only for the Qt
  TLS plugin, which is not shipped) and `qdirect2d`. Added: `ortools/.libs` (73 MB:
  ortools.dll links HiGHS, SCIP, protobuf, abseil and re2, all required).
* Linux: the build host's system libraries (below), the embedded platforms (eglfs, linuxfb,
  Vulkan KHR display, evdev input), `strip --strip-unneeded` outside PySide6/shiboken6
  (40.7 MB), and the second executable (`rslaser-console` is a symlink).
* OR-Tools is the largest optional part (72 MB on Linux and Windows, 59 MB on macOS):
  `python packaging/build.py --slim` leaves it, spyrrow and Ruckig out.

## Linux: glibc floor and target libraries

The Linux bundle needs **glibc 2.34 or newer and libstdc++ with GLIBCXX_3.4.29 (GCC 11) or
newer**, for example Ubuntu 22.04+, Debian 12+, RHEL/Rocky/Alma 9+ or Fedora 35+. The floor
comes from PySide6 6.12's manylinux_2_34 wheels: `libQt6Core.so.6` is the newest requirement
(GLIBC_2.34, GLIBCXX_3.4.29, CXXABI_1.3.13). `build.py` reads the version references of every
ELF file (`symbol_floor` in `build-info.json`), and CI fails when a file needs more than 2.34
(`--glibc-floor 2.34`). The bundle is built on `ubuntu-22.04`, the oldest GitHub runner
(20.04 was retired), so the few host libraries it keeps come from the oldest release. On
22.04 they need glibc 2.14 at most. On a newer host they can need more: Ubuntu 24.04's
`libxcb-cursor.so.0` needs GLIBC_2.38, so a local `--glibc-floor 2.34` build there fails. That
is intended: build the bundles you publish on 22.04.

PyInstaller copies every library the bundled binaries link to, including the host's. Following
PyInstaller (no glibc, GL or libxcb), the manylinux policy (no C/C++ runtime, X11 core, glib)
and Qt's "Qt for X11 Requirements" (the system provides xcb, xkbcommon, fontconfig, freetype
and D-Bus), the bundle drops every library resolved from `/lib`, `/usr/lib` (and `lib64`,
`/usr/local/lib`). Only the X11 helper libraries that a minimal desktop may lack stay:
`libxcb-cursor`, `-icccm`, `-image`, `-keysyms`, `-render-util`, `-util` and
`libxkbcommon-x11` (`HOST_LIB_KEEP`). Any other host library fails the build. So the target
provides, like any desktop that runs a pip-installed PySide6 (Debian/Ubuntu package names):
`libc6 libstdc++6 libgcc-s1 libglib2.0-0 libdbus-1-3 libfontconfig1 libfreetype6 libx11-6
libx11-xcb1 libxcb1 libxkbcommon0 libegl1 libgl1 libzstd1`, plus `libcups2` for printing to a
printer (without it, the print dialog offers only PDF) and `libwayland-client0` on Wayland.
Before this change the bundle shipped the build host's CUPS, gnutls, p11-kit, nettle, krb5,
OpenSSL, systemd and libstdc++.

## Release page

The owner publishes; the assets come from a green Package run on main (workflow_dispatch:
`gh workflow run package.yml -R rahilm/fiber_laser --ref main`):

```sh
run=<id of the green Package run on main>
gh run download $run -R rahilm/fiber_laser -D assets/
mkdir upload
cp assets/wheels-*/*.whl assets/sdist/*.tar.gz upload/
# the project's plugins and their index (the app's default plugin repository: the index URL
# .../releases/latest/download/rslaser-plugin-index.json and the relative wheel URLs in it only
# work when the three are assets of the same release)
cp assets/plugins/*.whl assets/plugins/SHA256SUMS assets/plugins/rslaser-plugin-index.json upload/
for os in Linux Windows macOS; do
  cp assets/rslaser-$os/rslaser-*.zip assets/rslaser-$os/rslaser-*.tar.gz upload/ 2>/dev/null
  cp assets/rslaser-$os/build-info.json upload/build-info-$os.json
done
gh release create vX.Y.Z-rcN --draft --prerelease --target main -t "rslaser X.Y.Z rcN" \
  --notes-file notes.md upload/*
```

A draft release creates its tag only when it is published. Assets: 12 wheels (cp312 / cp313 /
cp314 x manylinux x86_64, manylinux aarch64, win_amd64, macosx_11_0_arm64), the sdist, the Windows
(`.zip`), Linux and macOS (`.tar.gz`, the `.app` inside) one-folder bundles and their
`build-info-<OS>.json` (bundled distributions, sizes, LGPL check, smoke-test output), and the
project's plugin wheels with `SHA256SUMS` and `rslaser-plugin-index.json` (job `plugins`; the
application's default plugin repository, docs/dev/PLUGIN_STANDARD.md). Without
the signing secrets the bundles are unsigned. Say so in the notes, with what the user does:

> The Windows and macOS builds of this release are not signed. **Windows:** SmartScreen says
> "Windows protected your PC": choose **More info › Run anyway**. **macOS 15 and later:** open
> `rslaser.app` once, then **Open Anyway** in System Settings › Privacy & Security (macOS 14:
> Control-click › Open), or run `xattr -dr com.apple.quarantine rslaser.app`. On the first
> connection to the card allow rslaser to find devices on the local network (System Settings ›
> Privacy & Security › Local Network); an unsigned build may ask again after an update.

The release stays a draft until the owner publishes it. `gh release download` and
`gh run download` set no quarantine mark, a browser download does: try the macOS bundle from a
browser download before publishing.

**Build provenance.** On a `v*` tag push, the `attest` job of package.yml signs a SLSA build
provenance attestation (Sigstore, through the job's OIDC token; no secret, no repository
setting) for every wheel, the sdist, the plugin wheels with `SHA256SUMS` and the index, and the
bundle archives, as CI built them. Anyone can check a download:
`gh attestation verify <file> --repo rahilm/fiber_laser`. The release assets uploaded by hand
must be those artifacts unchanged; a file rebuilt or re-signed outside CI has no attestation.

## CI runners and minutes

The repository is public, so GitHub's standard runners cost nothing. While it was private
(until 2026-10-19), macOS minutes counted 10x and Windows 2x against the plan, and the
included minutes ran out after a day of CI work. Measured 2026-10-19:

* `ci.yml`, per push since 2026-11-10: Python 3.12 on Linux, Windows and macOS, and 3.13 and
  3.14 on Linux only (the full 3.13 column runs nightly); the Linux 3.12 job also measures
  coverage; lint and architecture take under a minute. Measured in the 2026-11-09 deep review
  (F4): Linux 18-20 min, Windows 13-19 min, macOS 23-27 min per job (`macos-latest` is an Apple
  silicon VM whose timers fire late, see [TESTING.md](TESTING.md)), set by one 8-10 min layout
  test and the serial `timing` group; dropping Windows and macOS 3.13 from pushes saves about
  36 runner-minutes per push (about 16 net of the new Linux 3.14 job). The layout sweeps are
  now parametrised and the timing tests split into three groups
  ([TESTING.md](TESTING.md#parallel-runs-pytest-xdist)), which halved the affected files'
  wall time on the development host; the CI figures are to be re-measured on the next runs. On a private repository the macOS
  jobs are most of the billed cost (~200 Linux-equivalent minutes per push).
* `package.yml`: wheels (Linux x86_64 and the `ubuntu-24.04-arm` runner, Windows, macOS
  arm64; ~1-4 min each), sdist (< 1 min), bundles (Linux on ubuntu-22.04, Windows, macOS;
  ~2-4 min each). It runs on `v*` tags, on pull requests that touch the packaging inputs and on
  workflow_dispatch only.
* The arm64 Linux runner (`ubuntu-24.04-arm`) builds and tests the aarch64 wheels natively (no
  QEMU). No Intel macOS runner is used.

## Branch protection

The owner sets the branch protection of `main` on GitHub; nothing in the repository changes
it. Recommended (details in [CONTRIBUTING.md](../../CONTRIBUTING.md#branch-protection-recommended)):

* pull requests only, with code-owner review ([.github/CODEOWNERS](../../.github/CODEOWNERS));
* required status checks: `ubuntu-latest / Python 3.12`, `import contracts, types, i18n, docs`
  and `parity guard (goldens, parity fence)` (`.github/workflows/parity-guard.yml`: a change
  of `tests/golden/` or `rslaser/parity_ports/` needs the `parity-change` label or a
  `Parity-Change:` commit trailer; it also checks direct pushes to `main` that touch those
  paths, after the fact); `windows-latest / Python 3.12` and `macos-latest / Python 3.12`
  once stable. The parity guard runs on every pull request (only its push trigger has a
  `paths` filter), so it can be required; `ci.yml` has no `paths` filter at all, because a
  required check whose workflow is skipped stays pending and blocks the pull request.
  Instead its job `changed files` recognises a change of Markdown documents only (none of
  them read by a test by path): the test matrix then reports every check under its usual name
  with all steps skipped (green in seconds), and `import contracts, types, i18n, docs` checks
  the documents (links, the user guide's menu paths, `keyboard.md`, the help browser). The
  nightly run and the next code change run everything;
* linear history, no force pushes or deletions, no bypass for administrators;
* private vulnerability reporting enabled ([SECURITY.md](../../SECURITY.md)).

## Checklist

1. Contract green (goldens on 3.12 with `RSLASER_NATIVE=1` and `=0`, `tools/native_parity.py`
   on every OS, default suite, safety, command coverage, imports, mypy, docs links).
2. `docs/ROADMAP.md` ticked, user guide updated, screenshots refreshed.
3. `python packaging/build.py --smoke` on each OS (CI job "bundle" of package.yml), signed
   where credentials exist (`sign_windows.ps1`, `sign_macos.sh`); the `wheels` and `sdist`
   jobs green. Each bundle job's summary shows the bundle check: every shipped backend `ok`,
   in particular `OR-Tools (sort mode 20)` on Windows. It also shows the sizes (update "Bundle
   size" above) and, on Linux, the symbol floor and the host libraries left.
4. Licence notices (`LICENSES/` from `gen_licenses.py`) and [ASSETS.md](../ASSETS.md) up to date.
5. Release notes: what changed for operators, any new or changed `ParityProfile`, any golden
   change (`Parity-Change:` trailers since the last tag: `git log --grep '^Parity-Change:'
   vPREV..`); [CHANGELOG.md](../../CHANGELOG.md) updated.
