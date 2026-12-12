# ull-pocket

Unified firmware for the `ull-pocket` ESP32-C6 handheld, built on
`ull-esp-board-pocket`, [`pocket-logic` / `pocket-ui`](https://github.com/ullnorse/ull-pocket),
and the `ull-sht4x`, `ull-bmp580`, `ull-max17048`, `ull-lis2dw12` and
`ull-ssd1681` crates.

Reads the onboard 100 kHz I2C0 sensors, draws screens into
`ull_ssd1681::Framebuffer`, drives full and partial refreshes on the 1.54"
GDEY0154D67 e-paper panel, switches between the main and device-info screens on
UP / DN, refreshes readings on OK, lights the active-low red/blue user LEDs
while buttons are held, and enters deep sleep with RTC saved state when idle on
battery.

```sh
cargo c6-build --release -p ull-pocket
jumperwire test examples/ull-pocket/jumperwire-test.toml
jumperwire examples/ull-pocket/board.json --firmware target/riscv32imac-unknown-none-elf/release/ull-pocket --ms 3500 --epaper blocks
cargo c6-run --release -p ull-pocket   # flash over USB-C and show the log
```
