#!/usr/bin/env bash
# On a GitHub runner: checks the Apple secrets, puts the Developer ID certificate in a keychain
# that exists only for this step, and runs dmg.sh on the binaries already built.
#   packaging/macos/ci-sign.sh          # package (signed and notarised when the secrets are set)
#   packaging/macos/ci-sign.sh --check  # only check that the secrets make a complete set
# Secrets (repository settings, Actions): APPLE_CERT_P12_BASE64 (the Developer ID Application
# certificate and its key as a .p12, base64-encoded), APPLE_CERT_PASSWORD, APPLE_SIGN_APP_IDENTITY
# ("Developer ID Application: Name (TEAMID)"), and for notarisation either APPLE_ID,
# APPLE_TEAM_ID and APPLE_APP_PASSWORD or APPLE_API_KEY_ID, APPLE_API_ISSUER and
# APPLE_API_KEY_P8_BASE64. A tag build fails without them; a manual run packs an unsigned test
# image instead.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"

fail() {
  echo "::error::$1" >&2
  exit 1
}

identity=${APPLE_SIGN_APP_IDENTITY:-${APPLE_SIGNING_IDENTITY:-}}
cert=${APPLE_CERT_P12_BASE64:-}
password=${APPLE_CERT_PASSWORD:-}
apple="${APPLE_ID:-}${APPLE_TEAM_ID:-}${APPLE_APP_PASSWORD:-}"
api="${APPLE_API_KEY_ID:-}${APPLE_API_ISSUER:-}${APPLE_API_KEY_P8_BASE64:-}"

if [[ -z "$identity$cert$password$apple$api" ]]; then
  [[ -z ${REQUIRE_SIGNED:-} ]] || fail "A Mac release needs the Developer ID and notarisation secrets."
  echo "::warning::No Apple secrets are set. Packing an unsigned test image."
  [[ ${1:-} != --check ]] || exit 0
  NO_BUILD=1 exec packaging/macos/dmg.sh
fi

[[ -n $cert && -n $password && -n $identity ]] ||
  fail "Set APPLE_CERT_P12_BASE64, APPLE_CERT_PASSWORD and APPLE_SIGN_APP_IDENTITY together."
# Notarisation needs one complete set: a secret that is set but empty counts as missing.
complete() {
  local v
  for v in "$@"; do [[ -n $v ]] || return 1; done
}
complete "${APPLE_ID:-}" "${APPLE_TEAM_ID:-}" "${APPLE_APP_PASSWORD:-}" ||
  complete "${APPLE_API_KEY_ID:-}" "${APPLE_API_ISSUER:-}" "${APPLE_API_KEY_P8_BASE64:-}" ||
  fail "Set APPLE_ID, APPLE_TEAM_ID and APPLE_APP_PASSWORD (or the three APPLE_API_ secrets) for notarisation."
[[ ${1:-} != --check ]] || exit 0

umask 077
tmp=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/spacebooster-sign.XXXXXXXX")
keychain="$tmp/signing.keychain-db"
cleanup() {
  security delete-keychain "$keychain" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT
keychain_password=$(openssl rand -hex 32)
security create-keychain -p "$keychain_password" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$keychain_password" "$keychain"
printf '%s' "$cert" | base64 -D > "$tmp/certificate.p12"
security import "$tmp/certificate.p12" -k "$keychain" -P "$password" -T /usr/bin/codesign >/dev/null
rm -f "$tmp/certificate.p12"
security set-key-partition-list -S apple-tool:,apple: -s -k "$keychain_password" "$keychain" >/dev/null
security list-keychains -d user -s "$keychain" "$HOME/Library/Keychains/login.keychain-db"
unset APPLE_CERT_P12_BASE64 APPLE_CERT_PASSWORD
umask 022

REQUIRE_SIGNED=1 NO_BUILD=1 APPLE_SIGN_APP_IDENTITY="$identity" packaging/macos/dmg.sh
