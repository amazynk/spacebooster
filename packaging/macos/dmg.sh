#!/usr/bin/env bash
# Builds dist/Spacebooster-<version>-universal.dmg on macOS: a universal binary (arm64 and
# x86_64, with lipo), Spacebooster.app, and a disk image with an Applications link. With the
# credentials below it also signs the app and the image with a Developer ID, has Apple notarise
# both, and staples the tickets, so Gatekeeper opens the download without a warning.
#   packaging/macos/dmg.sh             # build both targets, then pack
#   NO_BUILD=1 packaging/macos/dmg.sh  # pack the existing target/<triple>/release builds
#   BIN=target/debug/spacebooster packaging/macos/dmg.sh
#                                      # pack one existing binary as it is, to try the packaging
#
# Signing. Without an identity the app gets an ad hoc signature: fine for trying the image on
# the Mac that built it, not for a download.
#   APPLE_SIGN_APP_IDENTITY  a "Developer ID Application: Name (TEAMID)" identity in the keychain
#                            (APPLE_SIGNING_IDENTITY and SIGN_IDENTITY are read too)
# Notarisation, with one of:
#   APPLE_API_KEY_ID, APPLE_API_ISSUER and APPLE_API_KEY_PATH (an AuthKey_XXXX.p8 file) or
#     APPLE_API_KEY_P8_BASE64 (the same file, base64-encoded)
#   APPLE_ID, APPLE_TEAM_ID and APPLE_APP_PASSWORD (an app-specific password)
#   NOTARY_PROFILE (a profile saved with `xcrun notarytool store-credentials`, for your own Mac)
# REQUIRE_SIGNED=1 fails instead of leaving an image that is unsigned or not notarised.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"
version=${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)}
identity=${APPLE_SIGN_APP_IDENTITY:-${APPLE_SIGNING_IDENTITY:-${SIGN_IDENTITY:-}}}

fail() {
  echo "dmg.sh: $1" >&2
  exit 1
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

notary=()
if [[ -n ${APPLE_API_KEY_ID:-} || -n ${APPLE_API_ISSUER:-} || -n ${APPLE_API_KEY_PATH:-} || -n ${APPLE_API_KEY_P8_BASE64:-} ]]; then
  key=${APPLE_API_KEY_PATH:-}
  if [[ -z $key && -n ${APPLE_API_KEY_P8_BASE64:-} ]]; then
    key="$work/AuthKey.p8"
    (umask 077 && printf '%s' "$APPLE_API_KEY_P8_BASE64" | base64 -D > "$key")
  fi
  [[ -n $key && -n ${APPLE_API_KEY_ID:-} && -n ${APPLE_API_ISSUER:-} ]] ||
    fail "an API key needs APPLE_API_KEY_ID, APPLE_API_ISSUER and APPLE_API_KEY_PATH or APPLE_API_KEY_P8_BASE64"
  notary=(--key "$key" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER")
elif [[ -n ${APPLE_ID:-} || -n ${APPLE_TEAM_ID:-} || -n ${APPLE_APP_PASSWORD:-} ]]; then
  [[ -n ${APPLE_ID:-} && -n ${APPLE_TEAM_ID:-} && -n ${APPLE_APP_PASSWORD:-} ]] ||
    fail "an Apple ID needs APPLE_ID, APPLE_TEAM_ID and APPLE_APP_PASSWORD"
  notary=(--apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD")
elif [[ -n ${NOTARY_PROFILE:-} ]]; then
  notary=(--keychain-profile "$NOTARY_PROFILE")
fi
if [[ -n ${REQUIRE_SIGNED:-} ]]; then
  [[ -n $identity ]] || fail "REQUIRE_SIGNED is set but there is no signing identity"
  [[ ${#notary[@]} -gt 0 ]] || fail "REQUIRE_SIGNED is set but there are no notarisation credentials"
fi
if [[ -z $identity && ${#notary[@]} -gt 0 ]]; then
  fail "notarisation credentials are set but there is no signing identity"
fi

# Sends one file to Apple and waits for the verdict; prints Apple's log when it is not accepted.
notarize() {
  local result="$work/notary.plist" status id
  xcrun notarytool submit "$1" "${notary[@]}" --wait --timeout 1h --output-format plist > "$result" ||
    { cat "$result" >&2; fail "could not submit $1 for notarisation"; }
  status=$(/usr/libexec/PlistBuddy -c 'Print :status' "$result" 2>/dev/null || true)
  if [[ $status != Accepted ]]; then
    id=$(/usr/libexec/PlistBuddy -c 'Print :id' "$result" 2>/dev/null || true)
    [[ -z $id ]] || xcrun notarytool log "$id" "${notary[@]}" >&2 || true
    fail "Apple did not accept $1 (status: ${status:-unknown})"
  fi
}

if [[ -n ${BIN:-} ]]; then
  [[ -f $BIN ]] || fail "BIN=$BIN is not a file"
  bin_dir="$work/bin"
  mkdir -p "$bin_dir"
  cp "$BIN" "$bin_dir/spacebooster"
  archs=$(lipo -archs "$BIN")
  [[ $archs == *arm64* && $archs == *x86_64* ]] && label=universal || label=${archs// /-}
else
  targets=(aarch64-apple-darwin x86_64-apple-darwin)
  if [[ -z ${NO_BUILD:-} ]]; then
    for t in "${targets[@]}"; do
      cargo build --release --locked -p spacebooster-cli --target "$t"
    done
  fi
  bin_dir=target/universal/release
  mkdir -p "$bin_dir"
  lipo -create -output "$bin_dir/spacebooster" "target/${targets[0]}/release/spacebooster" "target/${targets[1]}/release/spacebooster"
  label=universal
fi

stage=target/dmg
rm -rf "$stage"
mkdir -p "$stage"
app=$(packaging/macos/bundle.sh "$bin_dir" "$version" "$stage" | tail -n1)

if [[ -n $identity ]]; then
  # The hardened runtime and a secure timestamp are both required for notarisation.
  codesign --force --timestamp --options runtime \
    --entitlements packaging/macos/entitlements.plist --sign "$identity" "$app"
else
  echo "dmg.sh: no signing identity; the app gets an ad hoc signature" >&2
  codesign --force --sign - "$app"
fi
codesign --verify --deep --strict --verbose=2 "$app"

if [[ ${#notary[@]} -gt 0 ]]; then
  # The app first, so its ticket stays with it after it is dragged out of the image.
  ditto -c -k --keepParent "$app" "$work/Spacebooster.zip"
  notarize "$work/Spacebooster.zip"
  xcrun stapler staple "$app"
  xcrun stapler validate "$app"
fi

ln -s /Applications "$stage/Applications"
mkdir -p dist
out="dist/Spacebooster-$version-$label.dmg"
rm -f "$out"
hdiutil create -volname Spacebooster -srcfolder "$stage" -fs HFS+ -format UDZO "$out"

if [[ -n $identity ]]; then
  codesign --force --timestamp --sign "$identity" "$out"
fi
if [[ ${#notary[@]} -gt 0 ]]; then
  notarize "$out"
  xcrun stapler staple "$out"
  xcrun stapler validate "$out"
  codesign --verify --strict "$out"
  spctl --assess --type open --context context:primary-signature --verbose=2 "$out"
  echo "dmg.sh: signed, notarised and stapled" >&2
elif [[ -n $identity ]]; then
  echo "dmg.sh: signed but not notarised; Gatekeeper will still warn about this image" >&2
fi
echo "$out"
