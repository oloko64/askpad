#!/usr/bin/env bash
# Packs target/release/askpad into dist/ and checks the result.
# Usage: package.sh v1.2.3 linux|windows|macos
# For Linux, APPIMAGE_TOOLS is the folder that appimage-tools.sh filled.
set -euo pipefail

tag=$1
system=$2
version=${tag#v}

checksum() {
  if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

check_version() {
  local actual
  actual=$("$@" --version | tr -d '\r')
  if [[ "$actual" != "askpad $version" ]]; then
    echo "Expected version $version, got: $actual" >&2
    exit 1
  fi
}

rm -rf dist
mkdir dist
check=$(mktemp -d)
trap 'rm -rf "$check"' EXIT

case $system in
linux)
  name="askpad-$tag-linux-x86_64"
  file="$name.tar.gz"
  mkdir "dist/$name"
  install -m 755 target/release/askpad "dist/$name/askpad"
  install -m 644 LICENSE README.md assets/askpad.desktop "dist/$name/"
  install -m 644 assets/icon.png "dist/$name/askpad.png"
  tar --create --gzip --owner=0 --group=0 --directory dist --file "dist/$file" "$name"
  tar --extract --gzip --file "dist/$file" --directory "$check"
  check_version "$check/$name/askpad"

  app="$check/askpad.AppDir"
  mkdir -p "$app/usr/bin"
  install -m 755 target/release/askpad "$app/usr/bin/askpad"
  install -m 644 assets/askpad.desktop "$app/askpad.desktop"
  install -m 644 assets/icon.png "$app/askpad.png"
  ln -s askpad.png "$app/.DirIcon"
  # A wrapper script that sets library paths would also change Git and the browser.
  ln -s usr/bin/askpad "$app/AppRun"
  # Containers have no FUSE, so the AppImages unpack themselves to run.
  ARCH=x86_64 "$APPIMAGE_TOOLS/appimagetool" --appimage-extract-and-run \
    --runtime-file "$APPIMAGE_TOOLS/runtime" "$app" "dist/$name.AppImage"
  check_version "dist/$name.AppImage" --appimage-extract-and-run
  ;;
windows)
  name="askpad-$tag-windows-x86_64"
  file="$name.zip"
  mkdir "dist/$name"
  cp target/release/askpad.exe LICENSE README.md "dist/$name/"
  (cd dist && 7z a -bso0 "$file" "$name")
  (cd "$check" && 7z x -bso0 "$OLDPWD/dist/$file")
  check_version "$check/$name/askpad.exe"
  ;;
macos)
  name="askpad-$tag-macos-arm64"
  file="$name.zip"
  contents="dist/$name/askpad.app/Contents"
  mkdir -p "$contents/MacOS" "$contents/Resources"
  cp target/release/askpad "$contents/MacOS/"
  sed "s/VERSION/$version/" assets/Info.plist >"$contents/Info.plist"
  icons="$check/icon.iconset"
  mkdir "$icons"
  sips -z 128 128 assets/icon.png --out "$icons/icon_128x128.png" >/dev/null
  cp assets/icon.png "$icons/icon_256x256.png"
  cp assets/icon.png "$icons/icon_128x128@2x.png"
  iconutil --convert icns --output "$contents/Resources/askpad.icns" "$icons"
  cp LICENSE README.md "dist/$name/"
  # Without any signature, macOS refuses to start programs on Apple chips.
  codesign --force --sign - "dist/$name/askpad.app"
  ditto -c -k --keepParent "dist/$name" "dist/$file"
  ditto -x -k "dist/$file" "$check"
  codesign --verify "$check/$name/askpad.app"
  check_version "$check/$name/askpad.app/Contents/MacOS/askpad"
  ;;
*)
  echo "Unknown system: $system" >&2
  exit 1
  ;;
esac

rm -rf "dist/$name"
cd dist
for file in *; do
  checksum "$file" >"$file.sha256"
  checksum --check "$file.sha256"
done
