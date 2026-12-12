#!/usr/bin/env bash
# After a release is published to crates.io and GitHub, checks that cargo binstall resolves the new
# version to the release archive of every target that the release ships.
#
#   binstall.sh <version>
#
# Source compilation is off ("--strategies crate-meta-data" names the only strategy), so a missing or
# misnamed archive fails here instead of silently compiling on the runner. crates.io and its index
# need a while to show a new version, so each target is tried again a few times before it fails.
# BINSTALL_ATTEMPTS and BINSTALL_PAUSE_SECONDS change the patience (10 times, 30 seconds).
set -euo pipefail

die() {
  echo "error: $*" >&2
  exit 1
}

[ $# -eq 1 ] || die "usage: binstall.sh <version>"
version=$1
[[ $version =~ ^0\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-dev\.[1-9][0-9]*)?$ ]] ||
  die "\"$version\" is not a ZeroVer version"
attempts=${BINSTALL_ATTEMPTS:-10}
pause=${BINSTALL_PAUSE_SECONDS:-30}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

for target in $(bash "$here/release.sh" targets); do
  attempt=1
  # "=" asks for exactly this version, so a pre-release never resolves to a different one.
  until cargo-binstall --no-confirm --force --strategies crate-meta-data --targets "$target" \
    --install-path "$scratch/$target" --version "=$version" hostspire; do
    [ "$attempt" -lt "$attempts" ] ||
      die "cargo binstall did not resolve hostspire $version to the release archive of $target"
    echo "not there yet for $target (attempt $attempt of $attempts); waiting $pause seconds" >&2
    sleep "$pause"
    attempt=$((attempt + 1))
  done
  echo "cargo binstall installs hostspire $version for $target from the release archive"
done
