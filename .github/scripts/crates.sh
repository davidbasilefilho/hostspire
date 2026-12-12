#!/usr/bin/env bash
# Publishes the workspace's crates to crates.io in dependency order.
#
#   crates.sh check [cargo-args]
#       Packages and verifies every crate, with its dependencies taken from the workspace, without
#       uploading and without credentials. Runs on every pull request.
#   crates.sh publish
#       Uploads the crates that are not on crates.io yet. Needs CARGO_REGISTRY_TOKEN.
#
# A rerun after a partial failure completes only what is missing. A version that is already on
# crates.io is accepted after checking that the registry's checksum is the checksum of the crate
# this commit packages; a different one fails, because a published version is never replaced.
#
# Publishing skips the compile that "cargo publish" normally repeats: "check" did it already, on
# the same commit and without a token, so no build script of a dependency runs next to one.
set -euo pipefail

# The publishing order: a crate comes after every crate of this workspace it depends on. The
# repository tests check it against the manifests.
readonly CRATES=(hostspire-platform hostspire)
readonly INDEX=${CRATES_INDEX_URL:-https://index.crates.io}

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

cmd_check() {
  local args=() crate
  for crate in "${CRATES[@]}"; do args+=(--package "$crate"); done
  cargo publish --dry-run --locked "${args[@]}" "$@"
}

cmd_publish() {
  local version crate scratch local_sum registry_sum
  version=$(bash "$here/version.sh" check Cargo.toml)
  scratch=$(mktemp -d)
  trap 'rm -rf "$scratch"' EXIT
  for crate in "${CRATES[@]}"; do
    cargo package --locked --no-verify --quiet --package "$crate" --target-dir "$scratch"
    local_sum=$(sha256 "$scratch/package/$crate-$version.crate")
    registry_sum=$(registry_checksum "$crate" "$version")
    if [ -z "$registry_sum" ]; then
      echo "publishing $crate $version"
      cargo publish --locked --no-verify --package "$crate"
    elif [ "$registry_sum" = "$local_sum" ]; then
      echo "$crate $version is already on crates.io and matches this commit"
    else
      die "$crate $version is on crates.io with checksum $registry_sum, but this commit packages $local_sum; a published version is never replaced, so bump the version"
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
