#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(cargo metadata --format-version 1 --no-deps --locked | python3 -c 'import json,sys;print(json.load(sys.stdin)["packages"][0]["version"])')
cli_version=$(target/release/faderbird-cli --version)
[[ $cli_version == "faderbird $version" ]] || { echo "CLI version mismatch" >&2; exit 1; }
# The desktop forwards --version to the CLI, but runs --self-test itself.
desktop_report=$(target/release/faderbird --self-test)
grep -Fxq "Desktop version: $version" <<<"$desktop_report" || {
    echo "Desktop version mismatch" >&2
    exit 1
}
mkdir -p dist target
work=$(mktemp -d "$PWD/target/package.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
stage="$work/root"
case "$(uname -s)" in
    Darwin)
        arch=$(uname -m)
        app="$stage/Faderbird.app"
        bin="$app/Contents/MacOS"
        docs="$app/Contents/Resources"
        mkdir -p "$bin" "$docs"
        cp packaging/Info.plist "$app/Contents/Info.plist"
        plutil -replace CFBundleVersion -string "$version" "$app/Contents/Info.plist"
        plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
        plutil -lint "$app/Contents/Info.plist"
        icons="$work/Faderbird.iconset"
        mkdir "$icons"
        for size in 16 32 128 256 512; do
            sips -z "$size" "$size" assets/brand/faderbird-1024.png --out "$icons/icon_$size""x$size.png" >/dev/null
            sips -z "$((2*size))" "$((2*size))" assets/brand/faderbird-1024.png --out "$icons/icon_$size""x$size@2x.png" >/dev/null
        done
        iconutil --convert icns "$icons" -o "$docs/Faderbird.icns"
        ;;
    Linux)
        arch=$(dpkg --print-architecture)
        bin="$stage/usr/bin"
        docs="$stage/usr/share/doc/faderbird"
        mkdir -p "$bin" "$docs" "$stage/DEBIAN"
        install -m755 src/bin/pipewire.py "$bin/faderbird-pipewire"
        install -Dm644 assets/brand/faderbird.png "$stage/usr/share/icons/hicolor/512x512/apps/faderbird.png"
        install -Dm644 packaging/faderbird.desktop "$stage/usr/share/applications/faderbird.desktop"
        ;;
    *) echo "Unsupported build system" >&2; exit 1 ;;
esac
install -m755 target/release/faderbird target/release/faderbird-cli "$bin/"
mkdir -p "$docs/assets/brand"
cp README.md LICENSE THIRD_PARTY.md THIRD-PARTY-NOTICES.txt "$docs/"
cp assets/brand/faderbird.{png,svg} "$docs/assets/brand/"
# Exercise the public entry point and its bundled helper in isolation. Never
# ask CI for access to an actual desktop or an Automation permission prompt.
smoke_cli() (
    export HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config"
    mkdir -p "$HOME"
    local version_text help report
    version_text=$("$1/faderbird" --version)
    [[ $version_text == "faderbird $version" ]]
    help=$("$1/faderbird" ui --help)
    [[ $help == *"press ID"* && $help == *"scroll ID"* ]]
    report=$("$1/faderbird" self-test)
    [[ $report == *"Faderbird native audio self-test: PASS"* ]]
)
if [[ $(uname -s) == Darwin ]]; then
    codesign --force --sign - "$bin/faderbird-cli"
    codesign --force --sign - "$app"
    codesign --verify --strict --deep "$app"
    smoke_cli "$bin"
    output="dist/Faderbird-$version-macos-$arch.pkg"
    pkgbuild --root "$stage" --install-location /Applications --identifier io.github.mynameistito.voxarc --version "$version" --ownership recommended "$output"
    pkgutil --payload-files "$output" | sed 's|^\./||' >"$work/payload"
    for file in MacOS/faderbird MacOS/faderbird-cli Resources/THIRD-PARTY-NOTICES.txt; do
        grep -Fxq "Faderbird.app/Contents/$file" "$work/payload" || {
            echo "Missing $file in macOS installer" >&2
            exit 1
        }
    done
else
    mkdir "$work/debian"
    printf 'Source: faderbird\nSection: sound\nPriority: optional\nMaintainer: Faderbird contributors <mynameistito@users.noreply.github.com>\n\nPackage: faderbird\nArchitecture: any\nDescription: Faderbird desktop mixer\n' > "$work/debian/control"
    deps=$(cd "$work" && dpkg-shlibdeps -O root/usr/bin/faderbird root/usr/bin/faderbird-cli | sed 's/^shlibs:Depends=//')
    [[ -n "$deps" ]]
    cat > "$stage/DEBIAN/control" <<EOF
Package: faderbird
Version: $version
Section: sound
Priority: optional
Architecture: $arch
Maintainer: Faderbird contributors <mynameistito@users.noreply.github.com>
Conflicts: voxarc
Replaces: voxarc
Depends: $deps
Suggests: python3-gi, gir1.2-atspi-2.0, at-spi2-core, python3, pipewire-pulse, pulseaudio-utils, libasound2-plugins
Description: Native desktop mixer with per-source processing and local automation
EOF
    cat LICENSE THIRD-PARTY-NOTICES.txt > "$docs/copyright"
    output="dist/Faderbird-$version-linux-$arch.deb"
    # PR artifacts are temporary. Leave published installers at distro defaults.
    compression=()
    if [[ ${GITHUB_EVENT_NAME:-} == pull_request ]]; then
        compression=(-Zzstd -z3)
    fi
    dpkg-deb "${compression[@]}" --root-owner-group --build "$stage" "$output"
    dpkg-deb --info "$output"
    dpkg-deb --extract "$output" "$work/check"
    test -x "$work/check/usr/bin/faderbird"
    test -x "$work/check/usr/bin/faderbird-cli"
    "$work/check/usr/bin/faderbird-pipewire" --help
    cmp THIRD-PARTY-NOTICES.txt "$work/check/usr/share/doc/faderbird/THIRD-PARTY-NOTICES.txt"
    smoke_cli "$work/check/usr/bin"
fi
