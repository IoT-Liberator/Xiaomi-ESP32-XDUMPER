#!/usr/bin/env bash
# Build the same image on Ubuntu x86_64 for pull requests, main and release tags.
set -euo pipefail

echo "::group::Synthetic flash tests"
cargo test --release --locked --offline \
  --manifest-path tools/host-test/Cargo.toml \
  --target "$(rustc -vV | sed -n 's/^host: //p')"
echo "::endgroup::"

echo "::group::Espressif Xtensa Rust and GCC"
sdk="$(mktemp -d "$RUNNER_TEMP/xdumper.XXXXXXXX")"
rust_version=1.100.0.0
gcc_version=14.2.0_20260121
rust_base="https://github.com/esp-rs/rust-build/releases/download/v$rust_version"
gcc_base="https://github.com/espressif/crosstool-NG/releases/download/esp-$gcc_version"
(
  cd "$sdk"
  curl -fsSL "$rust_base/rust-$rust_version-x86_64-unknown-linux-gnu.tar.xz" -o rust.tar.xz
  curl -fsSL "$rust_base/rust-src-$rust_version.tar.xz" -o rust-src.tar.xz
  curl -fsSL "$gcc_base/xtensa-esp-elf-$gcc_version-x86_64-linux-gnu.tar.xz" -o gcc.tar.xz
  tar -xf rust.tar.xz
  tar -xf rust-src.tar.xz
  tar -xf gcc.tar.xz
  ./rust-nightly-x86_64-unknown-linux-gnu/install.sh --prefix="$sdk/esp" --disable-ldconfig
  ./rust-src-nightly/install.sh --prefix="$sdk/esp" --disable-ldconfig
)
export PATH="$sdk/esp/bin:$sdk/xtensa-esp-elf/bin:$PATH"
rustc -V
xtensa-esp-elf-objdump --version
echo "::endgroup::"

cargo build --release --locked
mkdir -p build
python3 tools/mkimage.py \
  target/xtensa-esp32-none-elf/release/ble-dumper \
  build/xdumper.bin --ota build/xdumper-ota.bin \
  --objdump xtensa-esp-elf-objdump
(cd build && sha256sum xdumper-ota.bin | tee SHA256SUMS)
