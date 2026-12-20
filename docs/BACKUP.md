# Receive a backup

[XDUMPER](../README.md) · [Build guide](BUILDING.md) · [Security policy](../SECURITY.md)

Prepare the receiving computer **before installing the OTA image**. A successful session ends with the original firmware booting again. The local backup file and its verification report remain on your computer.

## Prepare the client

Use a computer with Bluetooth LE, Python 3 and [Bleak](https://github.com/hbldh/bleak). Run these commands from the repository root in a POSIX shell. The CLI has been checked with Python 3.14 and Bleak 3.1.0.

```sh
python3 -m venv .venv
. .venv/bin/activate
python -m pip install -r host/requirements.txt
python host/xdump_ble.py dump --help
```

Use a **private file outside the checkout** containing the credentials for your own appliance. The client expects a JSON object with a decimal `did` and a `token` containing the 16-byte miIO token encoded as 32 hexadecimal characters. The example below refers to this existing file as `$HOME/.config/xdumper/device.json`. The client reads it locally. It does not sign in to a cloud account.

Choose a new private destination for each session. The client writes the output path you supply even if verification fails. Reusing the path can overwrite a good backup.

## Matter and Xiaomi full-flash backup

On an appliance running IoT Liberator Matter 0.9.1 or 0.9.2, use the matching
xdumper-matter-ota.bin from the Matter build and the authenticated LAN
maintenance operation miIO.xdumper. An appliance running 0.9.0 needs its
ordinary signed firmware update first. Preserve any original Xiaomi slot
you still need. Running the companion overwrites the inactive slot.
Choose the signed companion for the installed [Matter 0.9.1](https://github.com/IoT-Liberator/Xiaomi-ESP32-Matter/releases/tag/v0.9.1) or [Matter 0.9.2](https://github.com/IoT-Liberator/Xiaomi-ESP32-Matter/releases/tag/v0.9.2) version. The [XDUMPER release](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/releases/latest) provides `xdumper-ota.bin` for compatible Xiaomi firmware.

The updater checks the Matter header, release version, application descriptor
and signature. The companion selects the previous Matter application for
the next boot, copies that application into its own slot, then sends a
SHA-256-checked snapshot of the complete SPI flash over authenticated BLE.
This snapshot is taken after slot replacement, as in the original Xiaomi
workflow. On successful completion or a watchdog reset, the device returns
to Matter. INFO version 5 identifies the 0.9.1 full-flash plus eFuse format.

The signed Matter companion with SHA-256
`f6ef101ec5c327826c25fbdee1a56a91535ad982b45f7cfac2646eb44e4e1717`
completed this flow on two Mi Air Purifier 3H units and one MJSTG1. Each
authenticated BLE session yielded a verified 4 MiB flash file and 124-byte
readable eFuse file, with zero missing chunks, read errors and CRC errors.
Each unit reported `copy_status = 0` and `RD_DIS = 0`; after DONE, each
rebooted into Matter 0.9.1. Flash prefixes in both application slots matched
the exact signed Matter application installed during the test. That installed
application was an earlier 0.9.1 candidate. Matter applications rebuilt
after removal of the `replace_stock` gate differ and have only simulator
validation so far. The digest above identifies the tested companion build.

Use the **current Matter LAN token** in the private client file. The companion
reads it from the live Wi-Fi broker journal in the device-record range and
checks the enrollment record when present. It refuses an old Xiaomi token or
an inconsistent record; a factory reset may change the token.

Starting with 0.9.1 the BLE client also saves the readable eFuse RDATA registers into
a separate file with suffix .efuse.bin. The classic ESP32 exposes 124 bytes in this order.

| Block | RDATA register offsets | Bytes |
| --- | --- | ---: |
| 0 | 0x00 through 0x18 | 28 |
| 1 | 0x38 through 0x54 | 32 |
| 2 | 0x58 through 0x74 | 32 |
| 3 | 0x78 through 0x94 | 32 |

The INFO record carries these bytes with a CRC. The client records their
local SHA-256 and the RD_DIS flags in the private info report. Hardware
read protection can conceal key material, and the saved value of a
protected field must not be treated as its underlying programmed value.

The previous 0.9.0 Xiaomi package sends the complete 4 MiB SPI flash
without eFuse data and remains readable by the updated client. The
0.9.1 Xiaomi package uses the same full-flash workflow and adds the
eFuse snapshot. Keep all outputs private.

## Get the OTA package for Xiaomi

Download **[xdumper-ota.bin](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/releases/latest/download/xdumper-ota.bin)** and [SHA256SUMS](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/releases/latest/download/SHA256SUMS) from the [same release](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/releases/latest). In the download directory, run `shasum -a 256 -c SHA256SUMS` on macOS or `sha256sum -c SHA256SUMS` on Linux. A matching package prints `xdumper-ota.bin: OK`.

You can also [build from source](BUILDING.md#firmware). The equivalent file is `build/xdumper-ota.bin`. The release checksum applies to the downloaded package.

## Provision over the air

The following steps apply to Xiaomi firmware.

1. On a compatible classic ESP32 appliance, select **`xdumper-ota.bin`** in the existing authorized Xiaomi OTA update workflow. A compatible updater is required separately. This project provides the package and BLE client.
2. The updater writes the package into the inactive application slot and schedules that slot for boot. The package is a single ESP32 application with an OTA checksum trailer. It contains neither a bootloader nor a partition table.
3. On restart, the bootloader loads the application into internal RAM. The startup code moves staged sections into their final locations. On the normal path it selects the previous Xiaomi application for the next boot, erases the temporary slot and copies the original app into that slot. It reads the copy back and checks the embedded digest when present.
4. The firmware computes the flash digest and advertises as **XDUMPER**. If it finds no usable device token, it cannot authenticate a client and serves no backup.

Installing the update is a write operation. If you need the exact contents of the previous inactive slot, this workflow cannot preserve them. Compatibility depends on the bootloader, partition layout, flash configuration and updater. An incompatible image or interrupted update can leave the appliance unable to boot. Host tests cannot establish compatibility with a specific unit.

## Receive over Bluetooth LE

Run the following on the prepared computer, in the same shell. Allow the terminal to use Bluetooth if the OS asks. The command keeps the credential values out of the command line.

```sh
umask 077
backup_dir="$(mktemp -d "$HOME/xdumper.XXXXXXXX")"
python host/xdump_ble.py dump \
  --secret "$HOME/.config/xdumper/device.json" \
  --out "$backup_dir/flash.bin"
```

The client identifies the unit by DID and authenticates with HMAC-SHA256. It uses notifications when available and the negotiated ATT MTU is at least 247 bytes. Otherwise it reads individual records. In notification mode the client can request missing chunks again and signals completion after verification. In read mode, reading past a complete pass and disconnecting ends the session.

After 10 minutes of inactivity or three hours in total, the session ends on its own. If the firmware has a route back to Xiaomi, it reboots. Otherwise it can halt. A failed startup or an interrupted copy can leave the temporary image in place.

## Read the result

Check **both** the slot status and the backup result. They answer different questions.

| Client output or field in `flash.bin.info.json` | What it tells you |
| --- | --- |
| `stage0_status = 0` | The boot selector points to the original application slot. |
| `copy_status = 0` | The temporary slot now holds a verified copy of the original application. |
| `copy_status = 1` or a negative number | Replacement was skipped or failed. A successful transfer alone cannot confirm slot restoration. |
| `stage0_status = 2` | A fallback invalidated the XDUMPER image so the bootloader could try another app. This differs from a verified copy. |
| `MATCHES the unit's own SHA-256` and exit code 0 | All chunks arrived, the ESP32 reported zero read errors and the two digests agree. |
| `NOT VERIFIED` or a nonzero exit | Treat any output as unverified. A file can exist despite missing bytes, a skipped hash or read errors. |

A complete run produces `flash.bin` and `flash.bin.info.json`. Versions 0.9.1 and 0.9.2 also produce `flash.bin.efuse.bin`. Keep every output private, along with the credential file and terminal output. The backup covers SPI flash after slot replacement. This tool does not write backups back to an appliance.

For help, share only the model, versions, transfer mode, numeric status codes and a redacted description in [Discussions](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/discussions).
