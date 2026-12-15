# Contributing to XDUMPER

[Discussions](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/discussions) are a good place for model questions and design ideas. Use [issues](https://github.com/IoT-Liberator/Xiaomi-ESP32-XDUMPER/issues/new/choose) for a reproducible problem or a focused request. For sensitive reports, follow the [security policy](SECURITY.md).

## Start without an appliance

Run the [host tests](docs/BUILDING.md#host-tests) with stable Rust. Their synthetic flash is built in memory. Add a small regression case or improve the output for someone diagnosing a failed backup. Documentation improvements are welcome, especially if a step was unclear on your platform.

## Describe your change

Explain the behavior before and after the change. List the commands you ran, their results and anything you could not verify. Keep host tests, image packaging and observations on a real appliance separate. For changes to the BLE protocol, describe how existing clients behave. If boot selection changes, explain what the appliance can boot after an interrupted copy.

Use generated test data. Keep proprietary firmware, flash dumps, credentials, device IDs, addresses, complete logs and captures out of commits, screenshots and reports. Please follow the [code of conduct](CODE_OF_CONDUCT.md).
