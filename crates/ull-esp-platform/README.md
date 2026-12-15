# ull-esp-platform

Board-agnostic ESP32 / ESP32-C3 / ESP32-C6 / ESP32-S3 platform mechanics for Embassy-based [`ull-esp-rs`](https://github.com/ullnorse/ull-esp-rs) projects, built on `esp-hal 1.3`, `esp-rtos 0.5`, `esp-radio 1.0-rc`, and `esp-bootloader-esp-idf 0.7`.

## Modules

- `runtime`: max-clock config, 64 KiB heap setup, `esp-rtos` scheduler startup, logger and fatal-error app wrapper
- `wifi`: Embassy station bring-up with background reconnect and RSSI sampling, or the board's own WPA2 network with a fixed address and a DHCP server (`start_access_point`, not tried on hardware yet)
- `flash`, `settings`, `ota`: safe partition-scoped flash storage, dual-slot NVS settings, streaming signed OTA installer, and `otadata` health confirmation/rollback
- `setup`: captive Wi-Fi setup portal (`ull-setup-xxxx`), BOOT-hold and Wi-Fi-timeout watchers
- `fleet`: periodic check-in and signed OTA agent for `ull-fleet-rs`
- `watchdog`, `restart`: task progress pulses, TIMG1 hardware watchdog, and RTC-persistent reset/panic notes
- `i2c`, `spi`, `uart`: async peripheral initialization and shared-bus helpers

Enable one chip feature (`esp32`, `esp32c3`, `esp32c6`, or `esp32s3`), typically via a board crate (`ull-esp-board-*`).

## License

MIT
