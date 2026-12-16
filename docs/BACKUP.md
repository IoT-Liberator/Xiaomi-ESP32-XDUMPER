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

## Matter application backup

On an appliance already running IoT Liberator Matter 0.9.1, use the matching
`xdumper-matter-ota.bin` from the Matter build and the authenticated LAN
maintenance operation `miIO.xdumper`. An appliance running 0.9.0 needs its
ordinary signed firmware update first. Preserve any original Xiaomi slot
you still need. Running the companion overwrites the inactive slot.

The updater checks the Matter header, release version, application descriptor
and signature. The companion selects the previous Matter application for
the next boot. It returns only the application bytes including the IDF v1
signature. In the [BLE client](#receive-over-bluetooth-le), save the result
as `application.bin` and check for INFO version 4 and `matter-signed-app`.
The original Xiaomi workflow uses INFO version 3 and `spi-flash`.

Verify the saved application separately using the trusted public key for the
installed build. A BLE digest match only confirms the transfer.

```sh
espsecure verify-signature --version 1 --keyfile esp32-signing-public.pem application.bin
```

The client must report a verified transfer and the signature tool must report
`Signature is valid.` This file contains no partition table, settings or Matter
fabric. A complete device restore requires more than the application file.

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

A complete run produces **`flash.bin`** and **`flash.bin.info.json`**. Keep both private, along with the credential file and terminal output. A Xiaomi backup covers SPI flash and excludes eFuse register contents. A Matter backup covers the signed application alone. This tool does not write backups back to an appliance.

For help, share only the model, versions, transfer mode, numeric status codes and a redacted description in [Discussions](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/discussions).
