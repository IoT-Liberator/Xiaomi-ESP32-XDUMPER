![XDUMPER by IoT Liberator · One boot. One local backup.](docs/xdumper.svg)

[![License · Apache 2.0](https://img.shields.io/badge/License-Apache_2.0-166b61?style=flat-square)](LICENSE)
[![Sponsor d3vi1](https://img.shields.io/badge/%E2%99%A5_Sponsor-d3vi1-b32368?style=flat-square)](https://github.com/sponsors/d3vi1)
[![Discussions](https://img.shields.io/badge/Ask_a_question-Discussions-215577?style=flat-square)](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/discussions)

**Back up your Xiaomi appliance’s ESP32 flash before switching firmware.** XDUMPER arrives as an over-the-air update, runs entirely from internal RAM and sends the backup straight to your computer over Bluetooth LE. After a successful backup, the appliance restarts with its original Xiaomi firmware.

[**Build the OTA image**](docs/BUILDING.md) · [**Receive a backup**](docs/BACKUP.md) · [**Report a security concern**](SECURITY.md)

> **Development firmware for compatible ESP32 appliances.** The reference layout is a Mi Air Purifier 3H with 4 MiB of flash. This revision has been tested on a computer with synthetic data. It has yet to run on a physical appliance. OTA provisioning changes flash before the backup begins.

## How one boot is enough

The key moment comes **before Bluetooth starts**. Once the program is in RAM, XDUMPER selects the original Xiaomi slot for the next boot. It then erases its own slot and fills it with a verified copy of the Xiaomi application.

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

After authentication, the client receives **236-byte chunks** over BLE. CRC-32 catches damaged records. Once the client has all the bytes, it compares its own SHA-256 digest with the one the ESP32 computed over flash. A verified transfer ends with this line.

```text
MATCHES the unit's own SHA-256
```

**Keep the backup private.** It can contain Wi-Fi credentials and device secrets. Authentication controls who can request the data. XDUMPER does not encrypt the stream at the application layer. Use a controlled radio environment and keep dumps, tokens and logs out of GitHub.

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
