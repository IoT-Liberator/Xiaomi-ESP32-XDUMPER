# Build XDUMPER

[Project overview](../README.md) · [Backup guide](BACKUP.md) · [Contributing](../CONTRIBUTING.md)

Two builds serve different purposes. Stable Rust runs the in-memory tests on your computer. The ESP32 firmware needs the Espressif Xtensa Rust toolchain. All commands below start in the repository root.

## Host tests

Use a stable Rust toolchain with Rust 2024 support. The test crate has no external dependencies. It constructs synthetic partition tables and application images in memory, so you need no hardware, credentials or dumps.

```sh
cargo test --release --locked --offline \
  --manifest-path tools/host-test/Cargo.toml \
  --target "$(rustc -vV | sed -n 's/^host: //p')"
```

The explicit host target overrides the repository’s Xtensa target. With the same arguments, `cargo run` prints individual cases and finishes with `ALL OK`.

The tests exercise OTA selection, copy verification, interrupted writes, layouts with different slot sizes, read errors and synthetic HMAC vectors. They run the shared Rust logic on a computer. Boot ROM behavior and real radio transfers require hardware.

## Firmware

Use the [Espressif Rust toolchain](https://github.com/esp-rs/espup) for the classic Xtensa ESP32, with Rust sources for `build-std`, the [Espressif Xtensa GCC toolchain](https://github.com/espressif/crosstool-NG/releases) and Python 3. Run in a shell where `cargo` and `rustc` use the Espressif toolchain and `xtensa-esp-elf-gcc` and `xtensa-esp-elf-objdump` are on `PATH`. If you use rustup, select the Espressif toolchain for the firmware commands.

The reference build used Espressif Rust `1.100.0.0` (`rustc 1.100.0-nightly 860c29730`), Xtensa GCC `esp-14.2.0_20260121` and GNU objdump `2.43.1`. Cargo fetches [the pinned esp-hal revision](https://github.com/esp-rs/esp-hal/tree/0a6a528b9ae6ab689534ef319464c38f073b005f) and the other locked dependencies on the first build.

```sh
cargo build --release --locked
mkdir -p build
python3 tools/mkimage.py \
  target/xtensa-esp32-none-elf/release/ble-dumper \
  build/xdumper.bin \
  --ota build/xdumper-ota.bin \
  --objdump xtensa-esp-elf-objdump
```

The package name `ble-dumper` is intentional. The firmware recognizes its own application descriptor by that name. **XDUMPER** is the BLE name.

| Output | Purpose |
| --- | --- |
| `target/xtensa-esp32-none-elf/release/ble-dumper` | ELF executable and symbols for local inspection |
| `build/xdumper.bin` | ESP32 application image |
| `build/xdumper-ota.bin` | Application with the CRC trailer for the [OTA workflow](BACKUP.md#provision-over-the-air) |

## Matter companion

Run the host tests above again with `--features matter`. The extra suite
covers both slot orders, signature extent, complete flash hashing, storage
preservation and selection of the original Matter app on restart. The
client checks INFO version 5 and saves the readable eFuse snapshot separately.

```sh
cargo build --release --locked --features matter
python3 tools/mkimage.py \
  target/xtensa-esp32-none-elf/release/ble-dumper \
  build/xdumper-matter-app.bin --objdump xtensa-esp-elf-objdump
```

The executable name stays the same. The image descriptor becomes
`xdumper-matter`. This intermediate is unsigned and has no Xiaomi trailer.
The [Matter firmware repository](https://github.com/IoT-Liberator/Xiaomi-ESP32-Matter)
builds a pinned revision in a separate job, signs this intermediate with
the ESP32 release key, and verifies the final Matter OTA payload. The XDUMPER
workflow has no access to that key.

## Automated releases

[GitHub Actions](../.github/workflows/firmware.yml) runs the host suite and builds the OTA package on Ubuntu for pull requests and pushes to `main`. A `v*.*.*` tag runs the same [build script](../tools/ci-build.sh) from the tagged commit and publishes `xdumper-ota.bin` and `SHA256SUMS` as [release assets](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/releases).

For a release, update the package version in `Cargo.toml` and `Cargo.lock` so the application descriptor carries that version. Push an annotated tag such as `v0.9.0` with the release notes in its message.

## How the image fits in RAM

The [linker layout](../ld/xdump_memory.x) places code and constants in internal RAM. The Matter token reader occupies RTC fast instruction RAM. The stock bootloader can load only part of the executable address range directly. The [image builder](../tools/mkimage.py) stages the remaining code in available data RAM and records where each section belongs. At boot, [the startup code](../src/stage0.rs) copies the staged sections into place before the normal Rust runtime starts.

The packer replays those moves against the ELF and inspects early calls with objdump. A successful run includes these two lines.

```text
stage 1 / entry / .xdump_boot call check OK
replay of stage 1 matches the ELF
```

Those lines describe the generated image. They say nothing about whether a particular appliance will accept the OTA package. The flash header targets a 4 MiB classic ESP32 using DIO at 40 MHz.
