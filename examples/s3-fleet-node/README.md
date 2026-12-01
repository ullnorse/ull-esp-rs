# s3-fleet-node

Minimal ESP32-S3 fleet node: joins Wi-Fi, checks in with the ull-fleet server
(reporting `uptime_s`), and takes signed OTA updates with bootloader rollback,
the same agent as `sht3x-ssd1306`. Holding BOOT for 3 seconds reboots into
setup mode. esp-hal 1.2 has no driver for the S3's internal temperature
sensor, so there is no sensor reading.

Configuration is `~/.config/ull-esp/device.env` (see the main README).

```sh
cargo s3-build --release -p s3-fleet-node
```

First flash and updates: [`../ota-layout/README.md`](../ota-layout/README.md).
Publish updates with `CHIP=esp32s3 PARTITION_TABLE=examples/ota-layout/partitions.csv scripts/publish.sh <elf>`
from ull-fleet-rs.

The `panic-at-boot` feature builds an image that panics right after start, to
check that a bad update rolls back.
