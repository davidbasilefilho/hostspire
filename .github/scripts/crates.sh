#!/usr/bin/env bash
# Publishes the workspace's crates to crates.io in dependency order.
#
#   crates.sh check [cargo-args]
#       Packages and verifies every crate, with its dependencies taken from the workspace, without
#       uploading and without credentials. Runs on every pull request.
#   crates.sh publish
#       Uploads the crates that are not on crates.io yet. Needs CARGO_REGISTRY_TOKEN. The version
#       is the one in Cargo.toml, which the dev workflow has set to its development version (see
#       version.sh apply); nothing else in the checkout may differ from the commit.
#
# A rerun after a partial failure completes only what is missing. A version that is already on
# crates.io is accepted when it is this commit's own crate or the same commit's crate published by
# hand, which is how the first release goes out (docs/development.md): either the registry's
# checksum is the checksum of the crate this commit packages, or the crate says in its
# .cargo_vcs_info.json that it was packaged from this commit. Anything else fails, because a
# published version is never replaced.
#
# Publishing skips the compile that "cargo publish" normally repeats: "check" did it already, on
# the same commit and without a token, so no build script of a dependency runs next to one.
set -euo pipefail

# The publishing order: a crate comes after every crate of this workspace it depends on. The
# repository tests check it against the manifests.
readonly CRATES=(hostspire-platform hostspire)
readonly INDEX=${CRATES_INDEX_URL:-https://index.crates.io}
readonly DOWNLOADS=${CRATES_DOWNLOAD_URL:-https://static.crates.io/crates}

die() {
  echo "error: $*" >&2
  exit 1
}

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# Prints the checksum crates.io holds for $1 at version $2, or nothing when it holds none.
registry_checksum() {
  local name=$1 version=$2 body status
  body=$(mktemp)
  status=$(curl --silent --show-error --location --output "$body" --write-out '%{http_code}' \
    "$INDEX/${name:0:2}/${name:2:2}/$name") || {
    rm -f "$body"
    die "could not ask crates.io about $name"
  }
  case $status in
    200) grep -F "\"vers\":\"$version\"" "$body" | sed -n 's/.*"cksum":"\([0-9a-f]*\)".*/\1/p' | head -n 1 ;;
    404) ;;
    *)
      rm -f "$body"
      die "crates.io answered $status for $name"
      ;;
  esac
  rm -f "$body"
}

# Prints the commit that the published crate $1 at version $2 was packaged from, or nothing when it
# does not say. cargo records it in the crate as .cargo_vcs_info.json.
published_commit() {
  curl --silent --show-error --fail --location "$DOWNLOADS/$1/$1-$2.crate" |
    tar -xzO -f - "$1-$2/.cargo_vcs_info.json" 2>/dev/null |
    sed -n 's/.*"sha1": *"\([0-9a-f]\{40\}\)".*/\1/p' | head -n 1
}

# The dev workflow sets its version in Cargo.toml and Cargo.lock; any other difference from the
# commit would be published without anyone having reviewed it.
require_only_version_changes() {
  local other
  other=$(git status --porcelain | sed 's/^...//' | grep -v -x -e Cargo.toml -e Cargo.lock || true)
  [ -z "$other" ] || die "the checkout differs from the commit in more than the version: $other"
}

cmd_check() {
  local args=() crate
  for crate in "${CRATES[@]}"; do args+=(--package "$crate"); done
  cargo publish --dry-run --locked "${args[@]}" "$@"
}

cmd_publish() {
  local version crate scratch local_sum registry_sum from head
  version=$(bash "$here/version.sh" check Cargo.toml)
  require_only_version_changes
  head=$(git rev-parse HEAD)
  scratch=$(mktemp -d)
  trap 'rm -rf "$scratch"' EXIT
  for crate in "${CRATES[@]}"; do
    cargo package --locked --allow-dirty --no-verify --quiet --package "$crate" --target-dir "$scratch"
    local_sum=$(sha256 "$scratch/package/$crate-$version.crate")
    registry_sum=$(registry_checksum "$crate" "$version")
    if [ -z "$registry_sum" ]; then
      echo "publishing $crate $version"
      cargo publish --locked --allow-dirty --no-verify --package "$crate"
    elif [ "$registry_sum" = "$local_sum" ]; then
      echo "$crate $version is already on crates.io and matches this commit"
    else
      # A crate published by hand from this commit can differ in bytes (another cargo, another
      # line ending), so what it records about its origin decides.
      from=$(published_commit "$crate" "$version") || from=
      if [ "$from" = "$head" ]; then
        echo "$crate $version is already on crates.io, published from this commit"
      else
        die "$crate $version is on crates.io with checksum $registry_sum, but this commit packages $local_sum, and the published crate does not say it came from $head; a published version is never replaced, so raise the version"
      fi
    fi
  done
}

main() {
  local command=${1:-}
  [ $# -gt 0 ] && shift
  case $command in
    check) cmd_check "$@" ;;
    publish) cmd_publish ;;
    *) die "usage: crates.sh <check|publish>" ;;
  esac
}

main "$@"
