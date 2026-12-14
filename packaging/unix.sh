#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(cargo metadata --format-version 1 --no-deps --locked | python3 -c 'import json,sys;print(json.load(sys.stdin)["packages"][0]["version"])')
[[ $(target/release/voxarc-cli --version) == "voxarc $version" ]]
mkdir -p dist target
work=$(mktemp -d "$PWD/target/package.XXXXXXXX")
stage="$work/root"
case "$(uname -s)" in
    Darwin)
        arch=$(uname -m)
        app="$stage/VoxArc.app"
        bin="$app/Contents/MacOS"
        docs="$app/Contents/Resources"
        mkdir -p "$bin" "$docs"
        cp packaging/Info.plist "$app/Contents/Info.plist"
        plutil -replace CFBundleVersion -string "$version" "$app/Contents/Info.plist"
        plutil -replace CFBundleShortVersionString -string "$version" "$app/Contents/Info.plist"
        plutil -lint "$app/Contents/Info.plist"
        icons="$work/VoxArc.iconset"
        mkdir "$icons"
        for size in 16 32 128 256 512; do
            sips -z "$size" "$size" assets/voxarc.png --out "$icons/icon_$size""x$size.png" >/dev/null
            sips -z "$((2*size))" "$((2*size))" assets/voxarc.png --out "$icons/icon_$size""x$size@2x.png" >/dev/null
        done
        iconutil --convert icns "$icons" -o "$docs/VoxArc.icns"
        ;;
    Linux)
        arch=$(dpkg --print-architecture)
        bin="$stage/usr/bin"
        docs="$stage/usr/share/doc/voxarc"
        mkdir -p "$bin" "$docs" "$stage/DEBIAN"
        install -Dm644 assets/voxarc.png "$stage/usr/share/icons/hicolor/512x512/apps/voxarc.png"
        install -Dm644 packaging/voxarc.desktop "$stage/usr/share/applications/voxarc.desktop"
        ;;
    *) echo "Unsupported build system" >&2; exit 1 ;;
esac
install -m755 target/release/voxarc target/release/voxarc-cli "$bin/"
mkdir -p "$docs/assets"
cp README.md LICENSE THIRD_PARTY.md THIRD-PARTY-NOTICES.txt "$docs/"
cp assets/voxarc.png "$docs/assets/"
# Exercise the public entry point and its bundled helper in isolation. Never
# ask CI for access to an actual desktop or an Automation permission prompt.
smoke_cli() (
    export HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config"
    mkdir -p "$HOME"
    local version_text help report
    version_text=$("$1/voxarc" --version)
    [[ $version_text == "voxarc $version" ]]
    help=$("$1/voxarc" ui --help)
    [[ $help == *"press ID"* && $help == *"scroll ID"* ]]
    report=$("$1/voxarc" self-test)
    [[ $report == *"VoxArc native audio self-test: PASS"* ]]
)
if [[ $(uname -s) == Darwin ]]; then
    codesign --force --sign - "$bin/voxarc-cli"
    codesign --force --sign - "$app"
    codesign --verify --strict --deep "$app"
    smoke_cli "$bin"
    output="dist/VoxArc-$version-macos-$arch.pkg"
    pkgbuild --root "$stage" --install-location /Applications --identifier io.github.mynameistito.voxarc --version "$version" --ownership recommended "$output"
    pkgutil --payload-files "$output" | sed 's|^\./||' >"$work/payload"
    for file in MacOS/voxarc MacOS/voxarc-cli Resources/THIRD-PARTY-NOTICES.txt; do
        grep -Fxq "VoxArc.app/Contents/$file" "$work/payload" || {
            echo "Missing $file in macOS installer" >&2
            exit 1
        }
    done
else
    mkdir "$work/debian"
    printf 'Source: voxarc\nSection: sound\nPriority: optional\nMaintainer: VoxArc contributors <mynameistito@users.noreply.github.com>\n\nPackage: voxarc\nArchitecture: any\nDescription: VoxArc desktop mixer\n' > "$work/debian/control"
    deps=$(cd "$work" && dpkg-shlibdeps -O root/usr/bin/voxarc root/usr/bin/voxarc-cli | sed 's/^shlibs:Depends=//')
    [[ -n "$deps" ]]
    cat > "$stage/DEBIAN/control" <<EOF
Package: voxarc
Version: $version
Section: sound
Priority: optional
Architecture: $arch
Maintainer: VoxArc contributors <mynameistito@users.noreply.github.com>
Depends: $deps
Suggests: python3-gi, gir1.2-atspi-2.0, at-spi2-core
Description: Native desktop mixer with per-source processing and local automation
EOF
    cat LICENSE THIRD-PARTY-NOTICES.txt > "$docs/copyright"
    output="dist/VoxArc-$version-linux-$arch.deb"
    dpkg-deb --root-owner-group --build "$stage" "$output"
    dpkg-deb --info "$output"
    dpkg-deb --extract "$output" "$work/check"
    test -x "$work/check/usr/bin/voxarc"
    test -x "$work/check/usr/bin/voxarc-cli"
    cmp THIRD-PARTY-NOTICES.txt "$work/check/usr/share/doc/voxarc/THIRD-PARTY-NOTICES.txt"
    smoke_cli "$work/check/usr/bin"
fi
