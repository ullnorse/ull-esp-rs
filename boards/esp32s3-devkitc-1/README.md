# ull-esp-board-s3-devkitc

Board support package for the ESP32-S3-DevKitC-1 (`xtensa-esp32s3-none-elf`), built on [`ull-esp-platform`](https://github.com/ullnorse/ull-esp-rs).

## Mapped resources

- `watchdog` (`TIMG1`), `flash`, `wifi` (station + captive setup mode)
- `boot_button` (`GPIO0`, active-low) and `rgb_led` (`GPIO48` by default, or `GPIO38` with the `rgb-led-gpio38` feature)
- `i2c0` (`GPIO8` SDA, `GPIO9` SCL, 400 kHz default)
- `spi2` (`GPIO12` SCK, `GPIO13` MISO, `GPIO11` MOSI) + `spi2_cs` (`GPIO10`)

Use `Board::init()` for standard bring-up or `take_board!(peripherals)` when your app needs additional pins.

## License

MIT
