#!/usr/bin/env bash
# Sign, notarise, and staple the pure-Rust macOS rslaser.app bundle (Developer ID, hardened runtime).
#
# No-op (exit 0 with message) unless MACOS_SIGN_IDENTITY is set.
# Notarisation runs only when notarytool credentials are configured as well.
#
# Environment (CI repository secrets):
#   MACOS_SIGN_IDENTITY        "Developer ID Application: Name (TEAMID)"
#   MACOS_CERT_P12_BASE64      optional: base64-encoded .p12 cert + key imported into a temp keychain
#   MACOS_CERT_PASSWORD        optional: password for MACOS_CERT_P12_BASE64
#   notarytool credentials (either App Store Connect API key OR Apple ID):
#     NOTARY_KEY_ID, NOTARY_ISSUER_ID, NOTARY_KEY_P8_BASE64
#     or APPLE_ID, APPLE_TEAM_ID, APPLE_APP_PASSWORD
#
# Usage:
#   packaging/macos/sign_macos.sh [target/dist/stage/rslaser.app]
set -euo pipefail

APP="${1:-target/dist/stage/rslaser.app}"
HERE="$(cd "$(dirname "$0")" && pwd)"
ENTITLEMENTS="$HERE/entitlements.plist"

if [[ -z "${MACOS_SIGN_IDENTITY:-}" ]]; then
  echo "sign_macos: signing skipped (MACOS_SIGN_IDENTITY not set). Bundle remains unsigned/ad-hoc."
  exit 0
fi
[[ -d "$APP" ]] || { echo "sign_macos: error: $APP not found" >&2; exit 1; }
[[ -f "$ENTITLEMENTS" ]] || { echo "sign_macos: error: $ENTITLEMENTS not found" >&2; exit 1; }

cleanup() {
  if [[ -n "${KEYCHAIN:-}" ]]; then
    security delete-keychain "$KEYCHAIN" 2>/dev/null || true
  fi
  rm -rf "${TMPD:-}"
}
trap cleanup EXIT
TMPD="$(mktemp -d)"

if [[ -n "${MACOS_CERT_P12_BASE64:-}" ]]; then
  KEYCHAIN="$TMPD/rslaser-signing.keychain-db"
  KCPASS="$(uuidgen)"
  echo "$MACOS_CERT_P12_BASE64" | base64 --decode > "$TMPD/cert.p12"
  security create-keychain -p "$KCPASS" "$KEYCHAIN"
  security set-keychain-settings -lut 3600 "$KEYCHAIN"
  security unlock-keychain -p "$KCPASS" "$KEYCHAIN"
  security import "$TMPD/cert.p12" -k "$KEYCHAIN" -P "${MACOS_CERT_PASSWORD:-}" -T /usr/bin/codesign
  security set-key-partition-list -S apple-tool:,apple: -s -k "$KCPASS" "$KEYCHAIN" >/dev/null
  # shellcheck disable=SC2046
  security list-keychains -d user -s "$KEYCHAIN" $(security list-keychains -d user | tr -d '"')
fi

sign() {
  codesign --force --timestamp --options runtime --entitlements "$ENTITLEMENTS" \
           --sign "$MACOS_SIGN_IDENTITY" "$@"
}

echo "sign_macos: signing nested Mach-O binaries in $APP (inside out)"
while IFS= read -r -d '' f; do
  if file -b "$f" | grep -q "Mach-O"; then
    sign "$f"
  fi
done < <(find "$APP/Contents" -type f \( -perm -u+x -o -name "*.dylib" -o -name "*.so" \) -print0)

while IFS= read -r -d '' fw; do
  sign "$fw"
done < <(find "$APP/Contents" -type d -name "*.framework" -print0 | sort -rz)

sign "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"

if [[ -n "${NOTARY_KEY_ID:-}" && -n "${NOTARY_ISSUER_ID:-}" && -n "${NOTARY_KEY_P8_BASE64:-}" ]]; then
  echo "$NOTARY_KEY_P8_BASE64" | base64 --decode > "$TMPD/AuthKey.p8"
  NOTARY_ARGS=(--key "$TMPD/AuthKey.p8" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER_ID")
elif [[ -n "${APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_PASSWORD:-}" ]]; then
  NOTARY_ARGS=(--apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD")
else
  echo "sign_macos: signed and verified; notarisation skipped (no notarytool credentials)."
  exit 0
fi

echo "sign_macos: submitting $APP for notarisation"
ditto -c -k --keepParent "$APP" "$TMPD/rslaser-notarize.zip"
xcrun notarytool submit "$TMPD/rslaser-notarize.zip" "${NOTARY_ARGS[@]}" --wait --timeout 30m
xcrun stapler staple "$APP"
xcrun stapler validate "$APP"
spctl --assess --type execute --verbose=2 "$APP" || true
echo "sign_macos: done"
