![XDUMPER by IoT Liberator · One boot. One local backup.](docs/xdumper.svg)

[![License · Apache 2.0](https://img.shields.io/badge/License-Apache_2.0-166b61?style=flat-square)](LICENSE)
[![Sponsor d3vi1](https://img.shields.io/badge/%E2%99%A5_Sponsor-d3vi1-b32368?style=flat-square)](https://github.com/sponsors/d3vi1)
[![Discussions](https://img.shields.io/badge/Ask_a_question-Discussions-215577?style=flat-square)](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/discussions)

**Back up your Xiaomi appliance’s ESP32 flash before switching firmware.** XDUMPER arrives as an over-the-air update, runs entirely from internal RAM and sends the backup straight to your computer over Bluetooth LE. After a successful backup, the appliance restarts with its previous Xiaomi or IoT Liberator Matter firmware.

[**Download the OTA image**](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/releases/latest/download/xdumper-ota.bin) · [Release notes and SHA-256](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/releases/latest) · [Backup guide](docs/BACKUP.md) · [Build from source](docs/BUILDING.md)

Prepare the [BLE client](docs/BACKUP.md#prepare-the-client) before installing the update. The OTA package overwrites the inactive application slot before the backup begins.

The download above is for Xiaomi firmware. If the device runs Matter, choose the companion built for its installed version.

## Choose the firmware already running on your appliance

| Installed firmware | Package | What you receive | Next boot |
| --- | --- | --- | --- |
| Xiaomi | [xdumper-ota.bin](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/releases/latest/download/xdumper-ota.bin) | The complete post-installation SPI flash snapshot and readable eFuse registers | Xiaomi |
| IoT Liberator Matter 0.9.4 | [xdumper-matter-ota.bin](https://github.com/IoT-Liberator/Xiaomi-ESP32-Matter/releases/download/v0.9.4/xdumper-matter-ota.bin) | The complete post-installation SPI flash snapshot and readable eFuse registers | Matter |
| IoT Liberator Matter 0.9.2 | [xdumper-matter-ota.bin](https://github.com/IoT-Liberator/Xiaomi-ESP32-Matter/releases/download/v0.9.2/xdumper-matter-ota.bin) | The complete post-installation SPI flash snapshot and readable eFuse registers | Matter |
| IoT Liberator Matter 0.9.1 | [xdumper-matter-ota.bin](https://github.com/IoT-Liberator/Xiaomi-ESP32-Matter/releases/download/v0.9.1/xdumper-matter-ota.bin) | The complete post-installation SPI flash snapshot and readable eFuse registers | Matter |

The owner requests a single Matter maintenance boot over the local network. The signed companion preserves the previous Matter application as the return target and sends the full flash backup over authenticated BLE. Wi-Fi settings, pairing data and other private storage are included. The normal Matter update channel continues to accept only newer firmware for the installed project. [See the backup guide](docs/BACKUP.md#matter-and-xiaomi-full-flash-backup).

## Tested on appliances

The published Xiaomi workflow in **0.9.0** backed up **two Mi Air Purifier 3H units and one Mi Robot Vacuum-Mop Essential** over Bluetooth LE. Each appliance reported a verified copy of its original application in the update slot. All three 4 MiB backups matched the SHA-256 digest computed on the device.

| Appliance | Package | Units | Flash per unit | BLE transfer time | SHA-256 |
| --- | :---: | :---: | :---: | --- | :---: |
| Mi Air Purifier 3H (`zhimi.airpurifier.mb3`) | 0.9.0 | 2 | 4 MiB | 6 min 35 s and 7 min 03 s | 2/2 matched |
| Mi Robot Vacuum-Mop Essential · MJSTG1 (`mijia.vacuum.v2`) | 0.9.0 | 1 | 4 MiB | 6 min 01 s | 1/1 matched |
| Xiaomi Smart Air Purifier 4 Pro (`zhimi.airp.vb4`) | 0.9.2 | 1 | 4 MiB | 6 min 17 s | 1/1 matched |

All four runs used BLE notifications and finished with **zero missing chunks, zero read errors and zero CRC errors**. Times cover the transfer on those devices, excluding OTA installation and startup.

The **4 Pro** ran Xiaomi firmware 2.2.10, whose stock updater accepted the published 0.9.2 `xdumper-ota.bin`. The session also saved the 124 readable eFuse bytes with `RD_DIS = 0`. XDUMPER reported `copy_status = 0`, and the unit restarted on Xiaomi 2.2.10. Its partition table lists the same partitions as the 3H but has no MD5 entry, and its bootloader differs from the 3H unit used for comparison. The backup covers the ESP32 only.

The signed **0.9.1 Matter XDUMPER candidate** (`xdumper-matter-ota.bin`, SHA-256 `f6ef101ec5c327826c25fbdee1a56a91535ad982b45f7cfac2646eb44e4e1717`) also ran on **two 3H units and one MJSTG1**. On each unit, an authenticated HMAC BLE session saved the full 4 MiB post-restoration flash snapshot and 124 software-readable eFuse RDATA bytes (INFO v5). Device and local flash SHA-256 digests matched; the eFuse file's recorded hash matched a separate local computation. There were zero missing chunks, read errors and CRC errors. Each reported `copy_status = 0` and `RD_DIS = 0`, and returned to confirmed Matter 0.9.1 after DONE. The physical flash prefixes in both application slots matched the exact signed Matter application installed for this test.

Those devices ran an earlier signed Matter 0.9.1 candidate. The published Matter applications include a later change to inactive slot handling. The hardware results apply to the tested builds. Check the release checksums for the exact download.

## How one boot is enough

The key moment comes **before Bluetooth starts**. Once the program is in RAM, XDUMPER selects the previous application slot for the next boot. It then erases its own slot and fills it with a verified copy of that application. The table shows the Xiaomi path; the Matter companion follows the same return pattern with the previous Matter application.

| Step on a two-slot device | Original slot | Update slot | Running now |
| --- | --- | --- | --- |
| Install the OTA image | Xiaomi | XDUMPER | Xiaomi |
| Load XDUMPER into RAM | Xiaomi | XDUMPER | XDUMPER in RAM |
| Restore the update slot | Xiaomi | Xiaomi | XDUMPER in RAM |
| Transfer and verify the backup | Xiaomi | Xiaomi | XDUMPER in RAM |
| Restart the appliance | Xiaomi | Xiaomi | Xiaomi |

**One use means one boot session.** You can reconnect during that session. After a successful return to Xiaomi, another backup needs another OTA installation. No backup service stays running.

The snapshot captures flash **after** slot replacement. Both slots then hold the same Xiaomi application, and the boot selection has changed. Any older contents of the update slot were overwritten during provisioning. If the copy was skipped or failed, check the [reported status](docs/BACKUP.md#read-the-result) before assuming XDUMPER is gone.

## A backup for the device owner

Every unit advertises as **XDUMPER**. The client recognizes your appliance by its device ID (DID). For each connection, the ESP32 sends a fresh 16-byte random challenge and the DID. The client uses your device’s **miIO token** as the key to compute an HMAC-SHA256 tag over the random bytes followed by the DID. Knowing the DID alone is insufficient.

In Matter mode, XDUMPER reads the active LAN token from Matter's device-record journal in flash and checks the matching enrollment record. An old Xiaomi token cannot authorize a Matter backup after token rotation.

After authentication, the client receives **236-byte chunks** over BLE. CRC-32 catches damaged records. Once the client has all the bytes, it compares its own SHA-256 digest with the one the ESP32 computed over flash. A verified transfer ends with this line.

```text
MATCHES the unit's own SHA-256
```

**Keep the backup private.** Flash and eFuse files can contain Wi-Fi credentials, pairing data and device secrets. Hardware read-protected eFuse values cannot be recovered in software. Authentication controls who can request the data. XDUMPER does not encrypt the stream at the application layer. Use a controlled radio environment and keep dumps, tokens and logs out of GitHub.

## Inside the project

| Explore | Start here |
| --- | --- |
| RAM layout and bootloader handoff | [Linker scripts](ld/) · [Image builder](tools/mkimage.py) · [Early boot](src/stage0.rs) |
| Return to Xiaomi | [Slot selection](src/otasel.rs) · [Copy and verification](src/restore.rs) |
| Authenticated BLE backup | [Rust firmware](src/main.rs) · [Authentication](src/auth.rs) · [Python client](host/xdump_ble.py) |
| Try it without hardware | [Run the host tests](docs/BUILDING.md#host-tests) · [Synthetic flash](tools/host-test/src/fixture.rs) |

## Support IoT Liberator

[**♡ Sponsor @d3vi1**](https://github.com/sponsors/d3vi1) to help fund test appliances, compatibility work and documentation. You can also [contribute a test or a documentation fix](CONTRIBUTING.md), [report a problem](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/issues/new/choose) or [join a discussion](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/discussions).

Explore the companion projects [Xiaomi ESP32 Matter](https://github.com/IoT-Liberator/Xiaomi-ESP32-Matter) and [Xiaomi STM32 Embassy](https://github.com/IoT-Liberator/Xiaomi-STM32-Embassy).

## License

[Apache License 2.0](LICENSE) · [Attribution](NOTICE) · [Code of conduct](CODE_OF_CONDUCT.md)

Independent community project, unaffiliated with Xiaomi. The repository contains source code and synthetic fixtures. Xiaomi firmware and device backups are excluded.
