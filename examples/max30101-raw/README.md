# max30101-raw

Streams the raw red and IR samples of a MAX30101 (MikroE Heart rate 4 click,
I2C address 0x57) over the console as CSV, on an ESP32-S3-DevKitC-1 (see
`boards/esp32s3-devkitc-1`). No heart-rate or SpO2 algorithm, no Wi-Fi, no
updates.

Sensor setup: SpO2 mode (red and IR), 100 sps, 18-bit (411 us pulse), 4-sample
averaging, so 25 samples per second, 4096 nA range, LEDs at 6.2 mA
(`LED_AMPLITUDE` in `src/app.rs`). The sensor's almost-full interrupt (17
unread samples, about every 680 ms) pulls INT low; the firmware then reads
the interrupt status and drains the FIFO.

## Wiring

| Click | DevKitC-1 |
|---|---|
| SDA | GPIO8 |
| SCL | GPIO9 |
| INT | GPIO4 (open-drain, active low; internal pull-up enabled as a fallback) |
| 3V3 | 3V3 |
| 5V | 5V |
| GND | GND |

GPIO8/9 are the board crate's default I2C0 pins, run at 400 kHz. GPIO4 is
wiring for this example only. Avoid GPIO35-37 (octal PSRAM on R8 modules) and
GPIO26-32 (flash/PSRAM); see the board crate docs.

Click jumpers:

- VCCIO SEL to 3.3V (I2C and INT levels of the ESP32-S3).
- VCC LED to 5V. The green LED needs it; red and IR work without it, and this
  example only uses red and IR.

## Build and flash

```sh
cargo s3-run --release -p max30101-raw
```

`s3-run` builds for `xtensa-esp32s3-none-elf` and flashes with
`espflash flash --monitor --chip esp32s3`. Either USB-C port flashes the
board: the one marked UART goes through the USB-to-UART bridge, the other is
the native USB (USB-Serial-JTAG). If flashing fails, hold BOOT while pressing
RESET to enter download mode.

## Console output

```text
# die_temp_c 31.2500
# spo2 100 sps, 18 bit, averaging 4, 25 samples/s
t_ms,red,ir
12345,81234,92345
...
# lost 3
```

- `t_ms`: nominal sample time in ms since boot, 40 ms apart, counted from the
  moment the sensor started (lost samples keep their slot, so gaps show as
  gaps in time). It does not depend on when the FIFO was read.
- `red`, `ir`: right-justified 18-bit ADC codes (0 to 262143); a value that
  sits at 262143 is clipped, lower `LED_AMPLITUDE`.
- `# lost N`: the sensor dropped N samples because its FIFO overflowed.
- `# no INT in 2000 ms, reading anyway`: INT never went low; check the INT
  wire. The samples are still read.

## Capture to a file

esp-println sends to the native USB port as soon as a USB host is seen on it,
and to the bridge port (UART0) otherwise. Plug in only the port you use, then
capture on the PC. After flashing, press RESET so the program restarts
without the flasher, and close the monitor (`Ctrl-C`) before capturing:

```sh
# find the port: /dev/ttyACM0 (native USB) or /dev/ttyUSB0 (UART bridge)
stty -F /dev/ttyACM0 115200 raw -echo
cat /dev/ttyACM0 | tr -d '\r' | grep --line-buffered -E '^([0-9]+,|#|t_ms)' | tee capture.csv
```

or `espflash monitor --chip esp32s3 | grep ... | tee capture.csv`. The `grep`
drops the ROM and bootloader text printed before the program starts. Lines
starting with `#` are comments; skip them when loading the CSV
(`pandas.read_csv("capture.csv", comment="#")`).

Run on hardware (2026-11-29, ESP32-S3 clone + Heart rate 4 click): part ID,
configuration read-back, INT on GPIO4, 25 samples/s with no loss and die
temperature all check out. Readings stay near zero until the click's 5V pin
is powered (VCC LED jumper on 5V).
