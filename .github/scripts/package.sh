#!/usr/bin/env bash
# Packs the hostspire executables for one target, with the license and the readme, into an archive
# and its checksum file:
#
#   hostspire-<target>-<version>.tar.gz     (.zip for Windows targets)
#   hostspire-<target>-<version>.<ext>.sha256
#
#   package.sh <target|host> <output-directory> [<directory with the executables>]
#
# Run it from the repository root. The archive holds one folder, hostspire-<target>-<version>, with
# every executable of the package, which is where cargo binstall looks for them.
#
# Without a directory, the script builds what "cargo install hostspire" builds and needs no list of
# executable names; the target has to be installed already (rustup target add). With one, it packs
# the executables that an earlier "cargo install --root" made, so that a pull request builds its
# release binaries once and uploads exactly those.
set -euo pipefail

die() {
  echo "error: $*" >&2
  exit 1
}

[ $# -ge 2 ] && [ $# -le 3 ] || die "usage: package.sh <target|host> <output-directory> [<bin-directory>]"
target=$1
out=$2
prebuilt=${3:-}
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

target_args=()
if [ "$target" = host ]; then
  target=$(rustc -vV | sed -n 's/^host: //p')
else
  target_args=(--target "$target")
fi
[[ $target =~ ^[a-z0-9_]+-[a-z0-9_]+-[a-z0-9_]+(-[a-z0-9_]+)?$ ]] || die "\"$target\" is not a target triple"

version=$(bash "$here/version.sh" check Cargo.toml)
name=hostspire-$target-$version
case $target in
  *-windows-*) extension=zip ;;
  *) extension=tar.gz ;;
esac

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

make_zip() { # <archive> <folder>, from the folder's parent
  if command -v 7z >/dev/null 2>&1; then
    7z a -tzip -bd -bso0 "$1" "$2"
  else
    # bsdtar, which Windows ships, writes zip files when the name asks for one.
    "${SYSTEMROOT:-/c/Windows}/System32/tar.exe" -a -cf "$1" "$2"
  fi
}

mkdir -p "$out"
out=$(cd "$out" && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

if [ -z "$prebuilt" ]; then
  cargo install --path apps/hostspire --locked --no-track --force --root "$stage/install" \
    ${target_args[@]+"${target_args[@]}"}
  prebuilt=$stage/install/bin
fi
[ -d "$prebuilt" ] || die "\"$prebuilt\" is not a directory"

mkdir "$stage/$name"
cp "$prebuilt"/* "$stage/$name/"
cp LICENSE README.md "$stage/$name/"

archive=$out/$name.$extension
rm -f "$archive"
if [ "$extension" = zip ]; then
  (cd "$stage" && make_zip "$archive" "$name")
else
  tar -czf "$archive" -C "$stage" "$name"
fi
printf '%s  %s\n' "$(sha256 "$archive")" "$name.$extension" >"$archive.sha256"
echo "$archive"
