#!/usr/bin/env bash
# After a release is published on GitHub, checks that cargo binstall installs the release that was
# just created, for every target that it ships.
#
#   binstall.sh <version>
#
# The manifest of the checkout is given with --manifest-path, as cargo-binstall's SUPPORT.md
# describes for testing a manifest: binstall skips crates.io, so the check needs no published crate,
# and an exact --version names the release even when the manifest holds the plain version of a
# development release. Compiling and the third-party quick-install archives are disabled, so a
# missing, misnamed or mislaid archive fails here instead of being replaced by another source.
# BINSTALL_ATTEMPTS and BINSTALL_PAUSE_SECONDS change the patience against a transient failure
# (3 times, 15 seconds).
set -euo pipefail

die() {
  echo "error: $*" >&2
  exit 1
}

[ $# -eq 1 ] || die "usage: binstall.sh <version>"
version=$1
[[ $version =~ ^0\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-dev\.[1-9][0-9]*)?$ ]] ||
  die "\"$version\" is not a ZeroVer version"
attempts=${BINSTALL_ATTEMPTS:-3}
pause=${BINSTALL_PAUSE_SECONDS:-15}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

for target in $(bash "$here/release.sh" targets); do
  attempt=1
  until cargo-binstall --no-confirm --no-track --manifest-path apps/hostspire \
    --disable-strategies quick-install,compile --targets "$target" \
    --install-path "$scratch/$target" --version "=$version" hostspire; do
    [ "$attempt" -lt "$attempts" ] ||
      die "cargo binstall did not install hostspire $version for $target from the release archive"
    echo "failed for $target (attempt $attempt of $attempts); waiting $pause seconds" >&2
    sleep "$pause"
    attempt=$((attempt + 1))
  done
  echo "cargo binstall installs hostspire $version for $target from the release archive"
done
