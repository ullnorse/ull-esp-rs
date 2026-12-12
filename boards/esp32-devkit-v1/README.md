# ull-esp-board-devkit-v1

Board support package for the ESP32 DevKit V1 (`xtensa-esp32-none-elf`), built on [`ull-esp-platform`](https://github.com/ullnorse/ull-esp-rs).

## Mapped resources

- `watchdog` (`TIMG1`), `flash`, `wifi` (station + captive setup mode)
- `boot_button` (`GPIO0`, active-low) and `status_led` (`GPIO2`, active-high)
- `i2c0` (`GPIO21` SDA, `GPIO22` SCL, 400 kHz default)
- `spi2` (`GPIO18` SCK, `GPIO19` MISO, `GPIO23` MOSI) + `spi2_cs` (`GPIO5`)
- `uart2` (`GPIO17` TX, `GPIO16` RX)

Use `Board::init()` for the standard bring-up or `take_board!(peripherals)` to keep unmapped peripherals free.

## License

MIT
