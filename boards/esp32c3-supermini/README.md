# ull-esp-board-c3-supermini

Board support package for the ESP32-C3 SuperMini (`riscv32imc-unknown-none-elf`), built on [`ull-esp-platform`](https://github.com/ullnorse/ull-esp-rs) and matching `jumperwire`'s `c3-supermini` header layout (`GPIO0..=10`, `GPIO20`, `GPIO21`).

## Mapped resources

- `watchdog` (`TIMG1`), `flash`, `wifi` (station + captive setup mode)
- `boot_button` (`GPIO9`, active-low) and `status_led` (`GPIO8`, active-low)
- `i2c0` (`GPIO4` SDA, `GPIO5` SCL, 400 kHz default)
- `spi2` (`GPIO6` SCK, `GPIO2` MISO, `GPIO7` MOSI) + `spi2_cs` (`GPIO10`)

Use `Board::init()` for standard bring-up, or `take_board!(peripherals)` to keep `GPIO0`, `GPIO1`, `GPIO3`, `GPIO20`, `GPIO21`, and other peripherals available.

## License

MIT
