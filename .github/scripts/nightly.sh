#!/usr/bin/env bash
# Runs hostspire-platform under the tools that need a nightly compiler, on the dated nightly that
# mise.toml names in NIGHTLY_TOOLCHAIN. Only these two jobs use it; everything else builds on the
# pinned stable series.
#
#   nightly.sh miri
#       The tests that do not call the system, under Miri. A test that calls the system carries
#       #[cfg_attr(miri, ignore)], because Miri cannot run foreign code.
#   nightly.sh address
#       Every test, the real system calls included, under AddressSanitizer, where the toolchain
#       supports it; on any other system it says so and succeeds.
set -euo pipefail

die() {
  echo "error: $*" >&2
  exit 1
}

mode=${1:-}
toolchain=${NIGHTLY_TOOLCHAIN:-}
[ -n "$toolchain" ] || die "NIGHTLY_TOOLCHAIN is not set; run this through mise (mise run miri, mise run asan)"
package=hostspire-platform

install_nightly() {
  rustup toolchain install "$toolchain" --profile minimal --component miri --component rust-src --no-self-update
}

case $mode in
  miri)
    install_nightly
    # Miri runs without access to the system, so proptest must not look for a failure file.
    export PROPTEST_DISABLE_FAILURE_PERSISTENCE=true
    export PROPTEST_CASES=${PROPTEST_CASES:-16}
    cargo "+$toolchain" miri test --locked --package "$package"
    ;;
  address)
    install_nightly
    host=$(rustc "+$toolchain" -vV | sed -n 's/^host: //p')
    case $host in
      x86_64-unknown-linux-gnu | aarch64-unknown-linux-gnu | x86_64-apple-darwin | aarch64-apple-darwin | x86_64-pc-windows-msvc) ;;
      *)
        echo "AddressSanitizer is not supported on $host by this toolchain; skipping"
        exit 0
        ;;
    esac
    # An explicit --target keeps build scripts and proc macros from being instrumented. Doc tests
    # cannot run with a sanitizer, so only the library and integration tests run.
    export RUSTFLAGS="-Zsanitizer=address ${RUSTFLAGS:-}"
    cargo "+$toolchain" test --locked --package "$package" --target "$host" --lib --tests
    ;;
  *) die "usage: nightly.sh <miri|address>" ;;
esac
