#!/usr/bin/env bash
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/claim-tag.sh"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com

expect() {
  if [[ "$2" != "$3" ]]; then
    echo "FAIL $1: expected $2, got $3" >&2
    exit 1
  fi
  echo "ok   $1"
}

commit() {
  printf '[workspace.package]\nversion = "%s"\n' "$2" >"$1/Cargo.toml"
  git -C "$1" add Cargo.toml
  git -C "$1" commit --quiet --allow-empty --message "${3:-$2}"
}

claim() { (cd "$1" && "$script"); }

git init --quiet --bare --initial-branch main "$work/origin.git"
git clone --quiet "$work/origin.git" "$work/a" 2>/dev/null

commit "$work/a" 0.1.0
expect "first release uses the manifest version" v0.1.0 "$(claim "$work/a")"
expect "the same commit keeps its tag" v0.1.0 "$(claim "$work/a")"

commit "$work/a" 0.1.0
expect "the next commit raises the last number" v0.1.1 "$(claim "$work/a")"

git -C "$work/a" tag v0.1.10 && git -C "$work/a" push --quiet origin v0.1.10
git -C "$work/a" tag v9.0.0-beta && git -C "$work/a" push --quiet origin v9.0.0-beta
commit "$work/a" 0.1.0
expect "numbers sort as numbers and other tags are ignored" v0.1.11 "$(claim "$work/a")"

commit "$work/a" 0.2.0
expect "a higher manifest version is used as is" v0.2.0 "$(claim "$work/a")"

git -C "$work/a" push --quiet origin HEAD:main
for name in b c d; do
  git clone --quiet "$work/origin.git" "$work/$name"
  commit "$work/$name" 0.2.0 "$name"
done
for name in b c d; do claim "$work/$name" >"$work/$name.tag" 2>/dev/null & done
wait
expect "parallel runs get different tags" "v0.2.1 v0.2.2 v0.2.3" \
  "$(sort -V "$work"/{b,c,d}.tag | paste -sd ' ')"
