#!/usr/bin/env bash
# The version rules of the repository, in one place: the pull request checks, the release workflows
# and the repository tests all call this script.
#
#   version.sh check <manifest>
#       Prints the workspace version of <manifest> when it follows ZeroVer: 0.Y.Z for a release and
#       0.Y.Z-dev.N for a development pre-release, with N counting up from 1.
#   version.sh newer <head-manifest> <main-manifest>
#       The head carries a release version (0.Y.Z) that is higher than the version on main.
#   version.sh release <stable|dev> <manifest> <tags-file> <commit>
#       Plans the release of <commit> and prints key=value lines (version, tag, prerelease, skip,
#       tag_exists). <tags-file> holds one "<tag> <commit>" line for each existing release tag.
#       Stable releases carry 0.Y.Z and must be higher than every stable release. Development
#       releases carry 0.Y.Z-dev.N and must be higher than every release, stable or not. A tag that
#       already points at <commit> is a rerun and is accepted; a tag on another commit fails,
#       because a published version is never replaced. A stable version on dev is not a
#       development release, so the plan says skip=true.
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

cmd_newer() {
  [ $# -eq 2 ] || die "usage: version.sh newer <head-manifest> <main-manifest>"
  local head main
  head=$(cmd_check "$1")
  main=$(cmd_check "$2")
  parse "$head"
  [ "$DEV" -eq 0 ] ||
    die "a release into main carries a version 0.Y.Z, not the development version $head"
  [ "$(compare "$head" "$main")" = 1 ] ||
    die "the version $head must be higher than $main, the version on main"
  echo "$head is higher than $main"
}

cmd_release() {
  [ $# -eq 4 ] || die "usage: version.sh release <stable|dev> <manifest> <tags-file> <commit>"
  local channel=$1 manifest=$2 tags=$3 commit=$4 version
  [ -f "$tags" ] || die "$tags does not exist"
  [[ $commit =~ ^[0-9a-f]{40}$ ]] || die "\"$commit\" is not a full commit hash"
  version=$(cmd_check "$manifest")
  parse "$version"
  local dev=$DEV skip=false
  case $channel in
    stable)
      [ "$dev" -eq 0 ] || die "main releases a version 0.Y.Z, not the development version $version"
      ;;
    dev)
      if [ "$dev" -eq 0 ]; then
        skip=true
        echo "notice: $version is a release version, not 0.Y.Z-dev.N; nothing to release from dev" >&2
      fi
      ;;
    *) die "the channel is stable or dev, not \"$channel\"" ;;
  esac

  local tag_exists=false
  if [ "$skip" = false ]; then
    local tag tag_commit other conflict=""
    while read -r tag tag_commit; do
      [ -n "$tag" ] || continue
      other=${tag#"$TAG_PREFIX"}
      [ "$other" != "$tag" ] || continue
      parse "$other" || continue
      if [ "$other" = "$version" ]; then
        [ "$tag_commit" = "$commit" ] ||
          die "the tag $tag points at $tag_commit, not at $commit; a published version is never replaced, so bump the version"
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
  fi

  echo "version=$version"
  echo "tag=$TAG_PREFIX$version"
  if [ "$channel" = dev ]; then echo "prerelease=true"; else echo "prerelease=false"; fi
  echo "skip=$skip"
  echo "tag_exists=$tag_exists"
}

main() {
  local command=${1:-}
  [ $# -gt 0 ] && shift
  case $command in
    check) cmd_check "$@" ;;
    newer) cmd_newer "$@" ;;
    release) cmd_release "$@" ;;
    *) die "usage: version.sh <check|newer|release> ..." ;;
  esac
}

main "$@"
