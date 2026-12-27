#!/usr/bin/env bash
# scripts/promote on a throwaway repo: when the lock files conflict (each branch has its own VERSION), the target keeps
# its version and its own dependency updates, and still gets the source's. A real clash stops the merge.
set -euo pipefail
repo="$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)"
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp" GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
mkdir "$tmp/bin"; printf '#!/bin/sh\nexit 0\n' > "$tmp/bin/cargo"; chmod +x "$tmp/bin/cargo"; export PATH="$tmp/bin:$PATH"

# files VERSION DEP_A DEP_B
files() {
  echo "$1" > VERSION
  for d in . ui; do
    printf '[package]\nname = "rokast"\nversion = "%s"\n' "$1" > "$d/Cargo.toml"
    { printf '[[package]]\nname = "a"\nversion = "%s"\n\n' "$2"
      printf '[[package]]\nname = "rokast"\nversion = "%s"\n\n' "$1"
      printf '[[package]]\nname = "z1"\nversion = "1"\n\n[[package]]\nname = "z2"\nversion = "1"\n\n'
      printf '[[package]]\nname = "z3"\nversion = "%s"\n' "$3"; } > "$d/Cargo.lock"
  done
  git add -A; git commit -qm "$1 a=$2 z=$3"
}

git init -q --bare "$tmp/origin.git"
git clone -q "$tmp/origin.git" "$tmp/work" 2>/dev/null; cd "$tmp/work"
mkdir ui scripts; cp "$repo/scripts/promote" scripts/
git checkout -qb beta; files 1.0.0 1 1
git branch alpha; files 1.0.1-beta.1 1 2                       # beta: its version, and z3 updated
git checkout -q alpha; files 1.1.0-alpha.1 2 1                 # alpha: its version, and a updated (the security fix)
git push -q origin alpha beta

scripts/promote beta alpha >/dev/null
fail() { echo "test_promote: FAIL $*"; exit 1; }
[ "$(cat VERSION)" = 1.1.0-alpha.1 ] || fail "VERSION is $(cat VERSION)"
for f in Cargo.lock ui/Cargo.lock; do
  got="$(awk '/^name/ {n=$3} /^version/ {printf "%s=%s ", n, $3}' "$f")"
  [ "$got" = '"a"="2" "rokast"="1.1.0-alpha.1" "z1"="1" "z2"="1" "z3"="2" ' ] || fail "$f: $got"
done

git checkout -q beta; files 1.0.1-beta.2 3 2; git push -q origin beta   # both now change a
git checkout -q alpha
if scripts/promote beta alpha >/dev/null 2>&1; then fail "a real clash was merged"; fi
[ -z "$(git status --porcelain --untracked-files=no)" ] || fail "the aborted merge left the tree dirty"
echo "test_promote: ok"
