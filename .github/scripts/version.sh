#!/usr/bin/env bash
# The version rules of the repository, in one place: the pull request checks, the release workflows
# and the repository tests all call this script.
#
# The manifest always holds the next release version, a plain 0.Y.Z. Nobody writes a development
# number: the dev workflow derives 0.Y.Z-dev.N from the history and writes it into the checkout of
# the jobs that build and publish, and nowhere else.
#
#   version.sh plain <manifest>
#       Prints the workspace version of <manifest> when it is a plain ZeroVer release version 0.Y.Z.
#   version.sh check <manifest>
#       Prints the workspace version when it is ZeroVer in either form, 0.Y.Z or 0.Y.Z-dev.N with N
#       from 1; for the jobs that run after the version was applied.
#   version.sh newer <head-manifest> <main-manifest>
#       The head holds a plain version that is higher than the one on main. A main without a
#       manifest has no release yet, so there is nothing to be higher than.
#   version.sh derive <manifest> <commit>
#       Prints 0.Y.Z-dev.N for <commit>, where 0.Y.Z is the plain version of <manifest> and N is the
#       number of first-parent commits of <commit>. It rises with every commit of the branch and a
#       rerun gives the same number. It fails in a shallow clone, which would count too few.
#   version.sh apply <version> [<directory>]
#       Writes <version> into <directory>/Cargo.toml (the workspace version and the version
#       requirements of the internal path dependencies) and updates the workspace packages in
#       <directory>/Cargo.lock; nothing else changes.
#   version.sh release <stable|dev> <version> <tags-file> <commit>
#       Plans the release of <commit> and prints key=value lines (version, tag, prerelease,
#       tag_exists). <tags-file> holds one "<tag> <commit>" line for each existing release tag.
#       Stable releases carry 0.Y.Z and must be higher than every stable release. Development
#       releases carry 0.Y.Z-dev.N and must be higher than every release, stable or not, so a dev
#       whose manifest is not above main's fails here. A tag that already points at <commit> is a
#       rerun and is accepted; a tag on another commit fails, because a published version is
#       never replaced.
#
# Written for bash 3.2, which macOS ships.
set -euo pipefail

readonly ZEROVER='^0\.(0|[1-9][0-9]{0,8})\.(0|[1-9][0-9]{0,8})(-dev\.([1-9][0-9]{0,8}))?$'
readonly TAG_PREFIX='hostspire-'

die() {
  echo "error: $*" >&2
  exit 1
}

# Sets MINOR, PATCH and DEV (0 for a release) from a ZeroVer version; fails for any other string.
parse() {
  [[ $1 =~ $ZEROVER ]] || return 1
  MINOR=${BASH_REMATCH[1]}
  PATCH=${BASH_REMATCH[2]}
  DEV=${BASH_REMATCH[4]:-0}
}

# Prints -1, 0 or 1 as $1 is lower than, equal to or higher than $2. A release is higher than the
# development versions that lead up to it.
compare() {
  local a_minor a_patch a_dev b_minor b_patch b_dev
  parse "$1" || die "$1 is not a ZeroVer version"
  a_minor=$MINOR a_patch=$PATCH a_dev=$DEV
  parse "$2" || die "$2 is not a ZeroVer version"
  b_minor=$MINOR b_patch=$PATCH b_dev=$DEV
  if [ "$a_dev" -eq 0 ]; then a_dev=1000000000; fi
  if [ "$b_dev" -eq 0 ]; then b_dev=1000000000; fi
  local pair
  for pair in "$a_minor $b_minor" "$a_patch $b_patch" "$a_dev $b_dev"; do
    # shellcheck disable=SC2086 # two plain numbers
    set -- $pair
    if [ "$1" -lt "$2" ]; then
      echo -1
      return
    fi
    if [ "$1" -gt "$2" ]; then
      echo 1
      return
    fi
  done
  echo 0
}

# Prints the version of [workspace.package] in the manifest $1.
read_version() {
  [ -f "$1" ] || die "$1 does not exist"
  local version
  version=$(awk '
    { sub(/\r$/, "") }
    /^\[/ { in_package = ($0 ~ /^\[workspace\.package\][ \t]*(#.*)?$/); next }
    in_package && /^version[ \t]*=[ \t]*"/ {
      line = $0
      sub(/^version[ \t]*=[ \t]*"/, "", line)
      sub(/".*$/, "", line)
      print line
      found++
    }
    END { exit (found == 1 ? 0 : 1) }
  ' "$1") || die "$1 must set version exactly once in [workspace.package]"
  echo "$version"
}

cmd_check() {
  [ $# -eq 1 ] || die "usage: version.sh check <manifest>"
  local version
  version=$(read_version "$1")
  parse "$version" ||
    die "the version \"$version\" in $1 is not ZeroVer: use 0.Y.Z, or 0.Y.Z-dev.N with N from 1"
  echo "$version"
}

cmd_plain() {
  [ $# -eq 1 ] || die "usage: version.sh plain <manifest>"
  local version
  version=$(cmd_check "$1")
  parse "$version"
  [ "$DEV" -eq 0 ] ||
    die "$1 holds the development version $version; the manifest holds the next release version 0.Y.Z, and the dev workflow derives the development number"
  echo "$version"
}

cmd_newer() {
  [ $# -eq 2 ] || die "usage: version.sh newer <head-manifest> <main-manifest>"
  local head main
  head=$(cmd_plain "$1")
  if [ ! -f "$2" ]; then
    echo "$head: main has no manifest yet, so there is no release to be higher than"
    return
  fi
  main=$(cmd_check "$2")
  [ "$(compare "$head" "$main")" = 1 ] ||
    die "the version $head must be higher than $main, the version on main: raise it to the next 0.Y.Z"
  echo "$head is higher than $main"
}

cmd_derive() {
  [ $# -eq 2 ] || die "usage: version.sh derive <manifest> <commit>"
  local plain count
  plain=$(cmd_plain "$1")
  [[ $2 =~ ^[0-9a-f]{40}$ ]] || die "\"$2\" is not a full commit hash"
  [ "$(git rev-parse --is-shallow-repository 2>/dev/null)" = false ] ||
    die "the history of this checkout is not complete, so its commits cannot be counted; check out with fetch-depth: 0"
  count=$(git rev-list --first-parent --count "$2") || die "git cannot count the commits of $2"
  [ "$count" -ge 1 ] || die "$2 has no commits"
  echo "$plain-dev.$count"
}

cmd_apply() {
  [ $# -ge 1 ] && [ $# -le 2 ] || die "usage: version.sh apply <version> [<directory>]"
  local version=$1 dir=${2:-.} edited
  parse "$version" || die "$version is not a ZeroVer version"
  [ -f "$dir/Cargo.toml" ] && [ -f "$dir/Cargo.lock" ] || die "$dir needs a Cargo.toml and a Cargo.lock"
  edited=$(mktemp)
  awk -v version="$version" '
    /^\[/ { section = $0; sub(/[ \t\r]*(#.*)?$/, "", section) }
    section == "[workspace.package]" && /^version[ \t]*=[ \t]*"/ {
      sub(/"[^"]*"/, "\"" version "\"")
      found++
    }
    section == "[workspace.dependencies]" && /path[ \t]*=/ && /version[ \t]*=[ \t]*"/ {
      sub(/version[ \t]*=[ \t]*"[^"]*"/, "version = \"" version "\"")
    }
    { print }
    END { exit (found == 1 ? 0 : 1) }
  ' "$dir/Cargo.toml" >"$edited" || {
    rm -f "$edited"
    die "$dir/Cargo.toml must set version exactly once in [workspace.package]"
  }
  cat "$edited" >"$dir/Cargo.toml"
  rm -f "$edited"
  # Only the packages of this workspace change in the lockfile; the dependencies stay as locked.
  (cd "$dir" && cargo update --workspace --quiet)
  echo "applied $version to $dir"
}

cmd_release() {
  [ $# -eq 4 ] || die "usage: version.sh release <stable|dev> <version> <tags-file> <commit>"
  local channel=$1 version=$2 tags=$3 commit=$4
  [ -f "$tags" ] || die "$tags does not exist"
  [[ $commit =~ ^[0-9a-f]{40}$ ]] || die "\"$commit\" is not a full commit hash"
  parse "$version" || die "the version \"$version\" is not ZeroVer"
  case $channel in
    stable)
      [ "$DEV" -eq 0 ] || die "main releases a version 0.Y.Z, not the development version $version"
      ;;
    dev)
      [ "$DEV" -ne 0 ] || die "dev releases a development version 0.Y.Z-dev.N, not $version"
      ;;
    *) die "the channel is stable or dev, not \"$channel\"" ;;
  esac

  local tag tag_commit other conflict="" tag_exists=false
  while read -r tag tag_commit; do
    [ -n "$tag" ] || continue
    other=${tag#"$TAG_PREFIX"}
    [ "$other" != "$tag" ] || continue
    parse "$other" || continue
    if [ "$other" = "$version" ]; then
      [ "$tag_commit" = "$commit" ] ||
        die "the tag $tag points at $tag_commit, not at $commit; a published version is never replaced, so raise the version"
      tag_exists=true
      continue
    fi
    # A stable release only has to beat the other stable releases.
    if [ "$channel" = stable ] && [ "$DEV" -ne 0 ]; then continue; fi
    if [ "$(compare "$version" "$other")" != 1 ] && [ -z "$conflict" ]; then conflict=$other; fi
  done <"$tags"
  # A rerun on the commit that was already tagged is accepted whatever was released since.
  if [ "$tag_exists" = false ] && [ -n "$conflict" ]; then
    die "the version $version must be higher than the released version $conflict"
  fi

  echo "version=$version"
  echo "tag=$TAG_PREFIX$version"
  if [ "$channel" = dev ]; then echo "prerelease=true"; else echo "prerelease=false"; fi
  echo "tag_exists=$tag_exists"
}

main() {
  local command=${1:-}
  [ $# -gt 0 ] && shift
  case $command in
    plain) cmd_plain "$@" ;;
    check) cmd_check "$@" ;;
    newer) cmd_newer "$@" ;;
    derive) cmd_derive "$@" ;;
    apply) cmd_apply "$@" ;;
    release) cmd_release "$@" ;;
    *) die "usage: version.sh <plain|check|newer|derive|apply|release> ..." ;;
  esac
}

main "$@"
