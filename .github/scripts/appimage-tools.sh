#!/usr/bin/env bash
# Downloads the tools that package.sh needs for the AppImage.
# Usage: appimage-tools.sh folder
set -euo pipefail

folder=$1

# The runtime becomes a part of the file that users start, so both downloads
# have a fixed version and a checksum. Never use the "continuous" releases.
tool_version=1.9.1
tool_sha256=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
runtime_version=20251108
runtime_sha256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d

download() {
  curl --proto '=https' --tlsv1.2 --location --silent --show-error --fail --retry 3 \
    --output "$folder/$1" "https://github.com/AppImage/$2"
  echo "$3  $folder/$1" | sha256sum --check
}

mkdir -p "$folder"
download appimagetool "appimagetool/releases/download/$tool_version/appimagetool-x86_64.AppImage" "$tool_sha256"
download runtime "type2-runtime/releases/download/$runtime_version/runtime-x86_64" "$runtime_sha256"
chmod +x "$folder/appimagetool"
