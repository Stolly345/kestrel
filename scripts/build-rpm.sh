#!/bin/sh
# Build the .rpm: scripts/build-rpm.sh   (after `cargo build --release`; needs cargo-generate-rpm)
#   -> target/generate-rpm/kestrel-*.x86_64.rpm
# Always through this script, never a bare `cargo generate-rpm`: the library requirements must
# come from packaging/rpm/find-requires, and cargo-generate-rpm only takes that on the command
# line (an `auto-req` path in Cargo.toml is ignored). Left to itself it uses rpm's own script if
# rpm happens to be installed, and otherwise asks `ldd`, which puts the build machine's indirect
# libraries (Ubuntu's libjpeg.so.8 and co.) into the package: Fedora then refuses to install it
# (issue #7; 0.9.41 was built that way).
set -eu
cd "$(dirname "$0")/.."
command -v readelf >/dev/null || { echo "needs readelf (binutils)" >&2; exit 1; }
cargo generate-rpm -p crates/kestrel --auto-req packaging/rpm/find-requires "$@"
