#!/usr/bin/env bash
# Creates and pushes the next release tag for HEAD, then prints it.
# Pushing the tag is the lock: when two runs pick the same version, one push
# fails and that run tries again with the next number.
set -euo pipefail

release_tags() {
  git tag "$@" | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V || true
}

manifest_version=$(sed -nE '/^\[workspace\.package\]/,/^\[/s/^version = "([0-9]+\.[0-9]+\.[0-9]+)"$/\1/p' Cargo.toml)
if [[ -z "$manifest_version" ]]; then
  echo "No version found in Cargo.toml" >&2
  exit 1
fi

for _ in {1..10}; do
  git fetch --quiet --tags origin

  existing=$(release_tags --points-at HEAD | tail -n 1)
  if [[ -n "$existing" ]]; then
    echo "$existing"
    exit 0
  fi

  latest=$(release_tags --list | tail -n 1)
  next="v$manifest_version"
  if [[ -n "$latest" && "$(printf '%s\n' "$latest" "$next" | sort -V | tail -n 1)" == "$latest" ]]; then
    next="${latest%.*}.$((${latest##*.} + 1))"
  fi

  git tag "$next" HEAD
  if git push --quiet origin "refs/tags/$next" >&2; then
    echo "$next"
    exit 0
  fi
  git tag --delete "$next" >/dev/null
  sleep 1
done

echo "Could not claim a release tag" >&2
exit 1
