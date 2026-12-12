# Wiring and bring-up

Round 1.28" 240 x 240 GC9A01 TFT module on an ESP32-S3-DevKitC-1. Wire with the
board unpowered. Module pin names vary; the usual ones are in the first column.

| Module pin | DevKitC-1 | Set in |
|---|---|---|
| VCC | 3V3 (**not** 5V) | |
| GND | GND | |
| SCL (SCK, CLK) | GPIO12 | board crate, SPI2 |
| SDA (MOSI, DIN) | GPIO11 | board crate, SPI2 |
| CS | GPIO10 | board crate, SPI2 |
| DC (RS, A0) | GPIO4 | `src/app.rs` |
| RST (RES) | GPIO5 | `src/app.rs` |
| BLK (BL), if present | GPIO6 | `src/app.rs` |

- `SCL` and `SDA` are SPI clock and data here, not I2C. Do not use GPIO8/9.
- The module is write-only. GPIO13 is set up as the bus's MISO: leave it free.
- A module without a BLK pin has its backlight always on; leave GPIO6 free.
- GPIO6 drives the module's backlight *enable* input. If your module's BLK pin
  is the backlight LED supply itself (no transistor on the module), do not
  connect it to a GPIO; wire it as the module's documentation says.

SPI mode 0 at 20 MHz (`SPI_MHZ` in `src/app.rs`): below the 40 MHz of the
simulated clock, for margin on breadboard wires.

## Build and flash

From the workspace root:

```sh
cargo s3-run --release -p round-clock
```

This builds for `xtensa-esp32s3-none-elf` and flashes with
`espflash flash --monitor --chip esp32s3`. Either USB-C port works. If flashing
fails, hold BOOT while pressing RESET to enter download mode.

## Expected result

Console (the jumperwire version prints the same lines, with its C3 pin numbers):

```text
gc9a01: SCL GPIO12, SDA GPIO11, DC GPIO4, CS GPIO10, RST GPIO5
tft on
clock face
10:08:00
10:08:01
```

The first time shown can be later than `10:08:00` by the whole seconds spent
since boot. Boot and logger lines may appear before these.

Screen: a navy face, white rim and 12 white hour marks, a thick white hour hand
pointing at 10, an orange minute hand a little past 1 (8 minutes), and a thin
red second hand stepping clockwise once a second.

## If the picture is wrong

The driver does not read from the panel, so the console prints the same lines
whether or not the screen works. Settings go in `panel_config()` in
`src/app.rs`:

```rust
use ull_gc9a01::{ColorOrder, Orientation};

fn panel_config() -> Config {
    Config {
        orientation: Orientation::Rotate0,
        color_order: ColorOrder::Bgr,
        inverted: true,
    }
}
```

| What you see | Cause | Fix |
|---|---|---|
| Upside down | module mounted the other way | `orientation: Orientation::Rotate0` (default here is `Rotate180`, header at top) |
| Turned a quarter | same | `Orientation::Rotate90` or `Rotate270` |
| Face dark red/brown, second hand blue, minute hand blue | red and blue swapped | `color_order: ColorOrder::Rgb` |
| Face pale yellow, rim and hour hand black | colours inverted | `inverted: false` (or `display.set_inversion(false)` after `init`) |
| Mirrored: hour hand points at 2, second hand runs anticlockwise | panel scans columns the other way | no `Config` field for this; see below |

Orientation can also be changed after `init` with
`display.set_orientation(...)`; it applies from the next flush.

For a mirrored picture, send Memory Access Control (`0x36`) with the MX bit
(`0x40`) flipped, after `display.init()` in `src/app.rs`:

```rust
use ull_gc9a01::madctl;

let value = madctl(Orientation::Rotate0, ColorOrder::Bgr) ^ 0x40; // 0x48
display
    .write_command(0x36, &[value])
    .await
    .map_err(AppError::Init)?;
```

This is for `Rotate0` and `Rotate180`; with `Rotate90` or `Rotate270` flip the
MY bit (`0x80`) instead. A later `set_orientation` undoes it.

| What you see | Check |
|---|---|
| Black, backlight off | BLK on GPIO6, VCC and GND |
| Backlight on, screen blank or white | SCL, SDA, DC, CS, RST in the table above |
| Noise, shifted or torn picture | shorter wires and a good GND; lower `SPI_MHZ` to 10 |
