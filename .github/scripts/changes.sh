#!/usr/bin/env bash
# Tells what a change needs, from the paths it touches:
#
#   changes.sh                      the paths, one per line, on standard input
#   changes.sh pull-request <n>     the files of pull request <n>, read with gh
#
#   code=true|false          false only when every path is documentation that no build, test or
#                            archive reads: docs/ and AGENTS.md. README.md is not among them,
#                            because a repository test checks its sections and the archives ship it.
#   platform=true|false      true unless the change stays inside apps/ or is documentation, so Miri
#                            and AddressSanitizer on hostspire-platform run when something that can
#                            change its result changed.
#   dependencies=true|false  true when Cargo.lock, a Cargo.toml, mise.toml or mise.lock changed,
#                            which is what makes the compiled dependencies of the cache differ.
#
# An empty or unreadable list means the paths are unknown, and unknown means everything is true.
# Environment for pull-request: GH_TOKEN and GITHUB_REPOSITORY (GH_REPO).
set -euo pipefail

die() {
  echo "error: $*" >&2
  exit 1
}

list=
case ${1:-} in
  "") list=$(cat) ;;
  pull-request)
    [[ ${2:-} =~ ^[0-9]+$ ]] || die "usage: changes.sh pull-request <number>"
    repository=${GH_REPO:-${GITHUB_REPOSITORY:-}}
    if [ -n "$repository" ] &&
      files=$(gh api "repos/$repository/pulls/$2/files" --paginate --jq '.[].filename' 2>/dev/null); then
      # GitHub lists at most 3000 files; a longer list is incomplete, so it decides nothing.
      if [ "$(printf '%s\n' "$files" | grep -c . || true)" -lt 3000 ]; then list=$files; fi
    fi
    ;;
  *) die "usage: changes.sh [pull-request <number>]" ;;
esac

code=false
platform=false
dependencies=false
seen=false
while IFS= read -r path || [ -n "$path" ]; do
  path=${path%$'\r'}
  [ -n "$path" ] || continue
  seen=true
  case $path in
    docs/* | AGENTS.md) continue ;;
    apps/*) code=true ;;
    *)
      code=true
      platform=true
      ;;
  esac
  case $path in
    Cargo.lock | Cargo.toml | */Cargo.toml | mise.toml | mise.lock) dependencies=true ;;
  esac
done <<<"$list"

if [ "$seen" = false ]; then
  code=true
  platform=true
  dependencies=true
fi
echo "code=$code"
echo "platform=$platform"
echo "dependencies=$dependencies"
