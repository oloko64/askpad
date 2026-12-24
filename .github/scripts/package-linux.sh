#!/usr/bin/env bash
# Packs target/release/askpad into dist/ and checks the result.
# Usage: package-linux.sh v1.2.3
set -euo pipefail

tag=$1
name="askpad-$tag-linux-x86_64"

rm -rf dist
mkdir -p "dist/$name"
install -m 755 target/release/askpad "dist/$name/askpad"
install -m 644 LICENSE README.md "dist/$name/"

cd dist
tar --create --gzip --owner=0 --group=0 --file "$name.tar.gz" "$name"
rm -rf "$name"
sha256sum "$name.tar.gz" >"$name.tar.gz.sha256"

sha256sum --check "$name.tar.gz.sha256"
check=$(mktemp -d)
trap 'rm -rf "$check"' EXIT
tar --extract --gzip --file "$name.tar.gz" --directory "$check"
actual=$("$check/$name/askpad" --version)
if [[ "$actual" != "askpad ${tag#v}" ]]; then
  echo "Expected version ${tag#v}, got: $actual" >&2
  exit 1
fi
