#!/usr/bin/env bash
# The GitHub release of one version: the tag hostspire-<version> and a release that holds, for every
# target below, the archive built by package.sh and its checksum file.
#
#   release.sh targets
#       Prints the target triples that a release ships, one per line.
#   release.sh plan <tag>
#       Prints build=true|false and the matrix of runners that have to build archives: every
#       target while the release does not exist, none once it does.
#   release.sh publish <tag> <commit> <prerelease:true|false> <directory>
#       Creates the release from the archives in <directory>, or accepts the one that exists.
#
# A release is created as a draft that holds every asset and is published last, which creates the
# tag on <commit> in the same step, so a published release is always complete. A rerun completes
# only what is missing: a draft left by a failed run is unpublished and is replaced, while a
# published release is accepted after checking that its tag points at <commit>, that every asset is
# there and that each archive's checksum is the one in its checksum file. Anything else fails,
# because a published version is never replaced.
#
# Environment: GH_TOKEN and GITHUB_REPOSITORY (GH_REPO is set from it).
set -euo pipefail

# <target> <runner that builds it>. Apple silicon builds the Intel macOS target by cross-compiling;
# the ARM Linux runner is native. Linux archives are built on the oldest runner image offered, so
# they run on the widest range of glibc versions.
readonly TARGETS=(
  "x86_64-pc-windows-msvc windows-latest"
  "aarch64-pc-windows-msvc windows-latest"
  "x86_64-unknown-linux-gnu ubuntu-22.04"
  "aarch64-unknown-linux-gnu ubuntu-22.04-arm"
  "x86_64-apple-darwin macos-latest"
  "aarch64-apple-darwin macos-latest"
)

die() {
  echo "error: $*" >&2
  exit 1
}

require_repository() {
  export GH_REPO=${GH_REPO:-${GITHUB_REPOSITORY:-}}
  [ -n "$GH_REPO" ] || die "GITHUB_REPOSITORY is not set"
}

# Prints the archive file name of a target, for the version in $1.
archive_name() {
  case $2 in
    *-windows-*) echo "hostspire-$2-$1.zip" ;;
    *) echo "hostspire-$2-$1.tar.gz" ;;
  esac
}

check_tag_name() {
  [[ $1 =~ ^hostspire-0\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-dev\.[1-9][0-9]*)?$ ]] ||
    die "\"$1\" is not a release tag, hostspire-0.Y.Z or hostspire-0.Y.Z-dev.N"
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# Prints "<name> <digest>" for each asset of the published release $1 and succeeds; fails with
# "absent" on stderr when there is none. Any other failure ends the script: only a 404 means that
# the release does not exist.
published_assets() {
  local output
  if output=$(gh api "repos/$GH_REPO/releases/tags/$1" --jq '.assets[] | .name + " " + (.digest // "")' 2>&1); then
    [ -z "$output" ] || echo "$output"
    return 0
  fi
  case $output in
    *"HTTP 404"*) return 1 ;;
    *) die "could not look up the release $1: $output" ;;
  esac
}

# Fails unless the tag $1 exists and points at the commit $2.
verify_tag() {
  local found type
  found=$(gh api "repos/$GH_REPO/git/ref/tags/$1" --jq '.object.type + " " + .object.sha') ||
    die "the tag $1 does not exist"
  type=${found%% *}
  found=${found#* }
  if [ "$type" = tag ]; then
    found=$(gh api "repos/$GH_REPO/git/tags/$found" --jq '.object.sha')
  fi
  [ "$found" = "$2" ] || die "the tag $1 points at $found, not at $2; a published version is never replaced, so bump the version"
}

# Fails unless the assets listed in $2 (the output of published_assets) are the complete set of
# the release $1 and every archive has the checksum its checksum file states.
verify_assets() {
  local tag=$1 listing=$2 version=${1#hostspire-} entry target archive digest recorded
  for entry in "${TARGETS[@]}"; do
    target=${entry%% *}
    archive=$(archive_name "$version" "$target")
    digest=$(grep -F -- "$archive " <<<"$listing" | head -n 1 | cut -d' ' -f2) || true
    grep -q -F -- "$archive.sha256 " <<<"$listing" || die "the release $tag has no $archive.sha256"
    [ -n "$digest" ] || die "the release $tag has no checksum for $archive"
    recorded=$(gh release download "$tag" --pattern "$archive.sha256" --output - | cut -d' ' -f1)
    [ "sha256:$recorded" = "$digest" ] ||
      die "$archive on the release $tag has the checksum $digest, but $archive.sha256 states $recorded"
  done
}

cmd_targets() {
  local entry
  for entry in "${TARGETS[@]}"; do echo "${entry%% *}"; done
}

cmd_plan() {
  [ $# -eq 1 ] || die "usage: release.sh plan <tag>"
  require_repository
  check_tag_name "$1"
  local entry matrix="" separator=""
  if published_assets "$1" >/dev/null; then
    echo "build=false"
    echo 'matrix={"include":[]}'
    return
  fi
  for entry in "${TARGETS[@]}"; do
    matrix="$matrix$separator{\"target\":\"${entry%% *}\",\"os\":\"${entry#* }\"}"
    separator=","
  done
  echo "build=true"
  echo "matrix={\"include\":[$matrix]}"
}

cmd_publish() {
  [ $# -eq 4 ] || die "usage: release.sh publish <tag> <commit> <prerelease:true|false> <directory>"
  local tag=$1 commit=$2 prerelease=$3 dir=$4 version listing entry target archive id
  require_repository
  check_tag_name "$tag"
  version=${tag#hostspire-}
  [[ $commit =~ ^[0-9a-f]{40}$ ]] || die "\"$commit\" is not a full commit hash"
  case $prerelease in true | false) ;; *) die "prerelease is true or false, not \"$prerelease\"" ;; esac

  if listing=$(published_assets "$tag"); then
    verify_tag "$tag" "$commit"
    verify_assets "$tag" "$listing"
    echo "the release $tag exists, is complete and matches; nothing to do"
    return
  fi

  local files=()
  for entry in "${TARGETS[@]}"; do
    target=${entry%% *}
    archive=$(archive_name "$version" "$target")
    [ -f "$dir/$archive" ] || die "$dir has no $archive"
    [ -f "$dir/$archive.sha256" ] || die "$dir has no $archive.sha256"
    [ "$(sha256 "$dir/$archive")" = "$(cut -d' ' -f1 <"$dir/$archive.sha256")" ] ||
      die "$archive does not have the checksum in $archive.sha256"
    files+=("$dir/$archive" "$dir/$archive.sha256")
  done

  # An unpublished draft is what a failed run leaves behind; it has no tag and no readers.
  for id in $(gh api "repos/$GH_REPO/releases" --paginate \
    --jq '.[] | select(.draft == true and .tag_name == "'"$tag"'") | .id'); do
    echo "removing the unpublished draft $id of $tag"
    gh api --method DELETE "repos/$GH_REPO/releases/$id"
  done

  local create=(--draft --target "$commit" --title "hostspire $version" --generate-notes)
  local publish=(--draft=false)
  if [ "$prerelease" = true ]; then
    create+=(--prerelease --latest=false)
    publish+=(--prerelease --latest=false)
  else
    local previous
    previous=$(gh release list --exclude-pre-releases --exclude-drafts --limit 1 --json tagName --jq '.[0].tagName // empty')
    # GitHub starts the notes at the previous release by date, which can be a development one.
    if [ -n "$previous" ]; then create+=(--notes-start-tag "$previous"); fi
    create+=(--latest)
    publish+=(--latest)
  fi
  gh release create "$tag" "${create[@]}" "${files[@]}"
  gh release edit "$tag" "${publish[@]}"
  verify_tag "$tag" "$commit"
  echo "published the release $tag"
}

main() {
  local command=${1:-}
  [ $# -gt 0 ] && shift
  case $command in
    targets) cmd_targets ;;
    plan) cmd_plan "$@" ;;
    publish) cmd_publish "$@" ;;
    *) die "usage: release.sh <targets|plan|publish> ..." ;;
  esac
}

main "$@"
