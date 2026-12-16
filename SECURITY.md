# Security policy

## Report a concern privately

[Open a private security advisory for XDUMPER](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/security/advisories/new). Keep security details out of public issues, discussions and pull requests.

If the form is unavailable, open an issue titled **Request for a private security contact** with only the question “How can I reach a maintainer privately?” Wait for a private channel before sharing details.

Include the commit, appliance model, original firmware version, test environment and observed impact. Describe whether the issue appeared during OTA, boot selection, slot replacement, BLE access, transfer verification or reboot. A short example using synthetic data is ideal. There is no need to repeat a risky test on a device.

**Keep private data out of every report, including private advisories.** Omit raw flash, eFuse snapshots, device files, account data, keys, tokens, DIDs, radio addresses, Wi-Fi details, full logs and packet captures. Use invented values in examples.

## Backup privacy

The client proves knowledge of a device token. The DID is visible during the exchange. The Xiaomi mode scans manufacturer records, which can retain older tokens. Matter mode reads the active token from its validated device-record journal, checks the enrollment record when present and does not accept a stale Xiaomi token.

The application adds no encryption to the backup stream. A successful challenge and matching SHA-256 digest tell you about access and transfer integrity. They do not provide confidentiality. Use a controlled radio environment and protect both the output directory and the computer receiving the backup. The
0.9.1 eFuse file contains all software-readable RDATA registers. Values hidden
by hardware read protection cannot be recovered through this interface.

## Supported code

Development takes place on `main`. Identify the exact revision in a report, including for older builds. Please coordinate disclosure with the maintainers while they assess the impact. There is no fixed response time or maintenance commitment for older revisions.
