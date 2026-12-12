# ull-esp-board-pocket

Board support package for the `ull-pocket` ESP32-C6 handheld (`riscv32imac-unknown-none-elf`), built on [`ull-esp-platform`](https://github.com/ullnorse/ull-esp-rs).

## Mapped resources

- `watchdog` (`TIMG1`), `flash`, `wifi`
- `i2c0` (`GPIO6` SDA, `GPIO7` SCL, 100 kHz for the onboard sensor bus)
- `buttons` (`up` on `GPIO2`, `ok` on `GPIO5`, `dn` on `GPIO9`, active-low)
- `user_led` (red on `GPIO8`, blue on `GPIO14`, active-low)
- `charger` (`CHG_DIS` on `GPIO15`), `wake_inputs` (`GPIO0`, `GPIO1`, `GPIO3`, `GPIO4`)
- `epd` (SSD1681 SPI2 bus and control pins on `GPIO18..=23`)

## License

MIT
