#!/usr/bin/env bash
# Builds the mixer for the platform this runs on and packs it for download.
# The release workflow (.github/workflows/release.yml) runs it on each
# platform; it also works locally:
#   scripts/package.sh            # result in dist/
#
# The file names carry no version, so the site can link to the latest
# release at a fixed address.
set -euo pipefail

cd "$(dirname "$0")/.."
version=$(cargo metadata --no-deps --format-version 1 |
    sed -n 's/.*"name":"milkwood","version":"\([^"]*\)".*/\1/p')
[ -n "$version" ] || { echo "cannot read the version of the milkwood package" >&2; exit 1; }

dist=dist
rm -rf "$dist"
mkdir -p "$dist"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

case "$(uname -s)" in
Darwin)
    # One binary for Apple Silicon and Intel.
    rustup target add aarch64-apple-darwin x86_64-apple-darwin
    cargo build --release --locked -p milkwood --target aarch64-apple-darwin
    cargo build --release --locked -p milkwood --target x86_64-apple-darwin

    app="$stage/Milkwood.app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp apps/milkwood/assets/icon.icns "$app/Contents/Resources/Milkwood.icns"
    lipo -create -output "$app/Contents/MacOS/milkwood" \
        target/aarch64-apple-darwin/release/milkwood \
        target/x86_64-apple-darwin/release/milkwood
    cat >"$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>Milkwood</string>
    <key>CFBundleDisplayName</key><string>Milkwood</string>
    <key>CFBundleIdentifier</key><string>app.milkwood.mixer</string>
    <key>CFBundleExecutable</key><string>milkwood</string>
    <key>CFBundleIconFile</key><string>Milkwood</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.music</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSMicrophoneUsageDescription</key><string>Milkwood mixes the sound of your microphones and audio interfaces.</string>
</dict>
</plist>
EOF
    dmg="$dist/Milkwood-macos.dmg"
    if [ -n "${MACOS_SIGN_IDENTITY:-}" ]; then
        # A Developer ID signature with the hardened runtime, which Apple's
        # notary service asks for. Under it the microphone needs its
        # entitlement, or the system gives the mixer silence.
        entitlements="$(mktemp -d)/entitlements.plist"
        cat >"$entitlements" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>com.apple.security.device.audio-input</key><true/>
</dict>
</plist>
EOF
        codesign --force --options runtime --timestamp \
            --entitlements "$entitlements" --sign "$MACOS_SIGN_IDENTITY" "$app"
        codesign --verify --strict --verbose=2 "$app"
    else
        # No Developer ID at hand. The ad-hoc signature is what Apple Silicon
        # needs to run the binary at all; Gatekeeper still warns.
        codesign --force --sign - "$app"
    fi
    ln -s /Applications "$stage/Applications"
    hdiutil create -volname Milkwood -srcfolder "$stage" -ov -format UDZO "$dmg"

    if [ -n "${MACOS_SIGN_IDENTITY:-}" ]; then
        codesign --force --timestamp --sign "$MACOS_SIGN_IDENTITY" "$dmg"
    fi
    if [ -n "${APPLE_API_KEY_PATH:-}" ]; then
        # Apple checks the image and issues a ticket. Stapled to the image,
        # it lets Gatekeeper open the download without asking Apple.
        notary=(--key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY_ID"
            --issuer "$APPLE_API_ISSUER_ID")
        result=$(xcrun notarytool submit "$dmg" "${notary[@]}" \
            --wait --timeout 30m --output-format json)
        echo "$result"
        if ! echo "$result" | grep -q '"status" *: *"Accepted"'; then
            id=$(echo "$result" | sed -n 's/.*"id" *: *"\([^"]*\)".*/\1/p' | head -1)
            [ -z "$id" ] || xcrun notarytool log "$id" "${notary[@]}" || true
            echo "Apple did not accept the image for notarization" >&2
            exit 1
        fi
        xcrun stapler staple "$dmg"
        spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
    fi
    ;;
Linux)
    cargo build --release --locked -p milkwood
    mkdir "$stage/milkwood"
    cp target/release/milkwood README.md "$stage/milkwood/"
    tar -C "$stage" -czf "$dist/Milkwood-linux-$(uname -m).tar.gz" milkwood
    ;;
MINGW* | MSYS* | CYGWIN*)
    cargo build --release --locked -p milkwood
    mkdir "$stage/Milkwood"
    cp target/release/milkwood.exe README.md "$stage/Milkwood/"
    (cd "$stage" && 7z a -tzip out.zip Milkwood >/dev/null)
    cp "$stage/out.zip" "$dist/Milkwood-windows-x86_64.zip"
    ;;
*)
    echo "unsupported platform: $(uname -s)" >&2
    exit 1
    ;;
esac

ls -l "$dist"
