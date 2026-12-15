# ull-esp-board-esp32-cam

Board support package for the AI-Thinker ESP32-CAM (`xtensa-esp32-none-elf`),
built on [`ull-esp-platform`](https://github.com/ullnorse/ull-esp-rs). Pure
Rust: no esp-idf and no esp32-camera component.

## Mapped resources

- `camera`: probes an OV3660 (SCCB `0x3C`) then an OV2640 (`0x30`), runs it
  as a JPEG source and captures with I2S0 camera mode and DMA into three PSRAM
  frame buffers (`ull_esp_platform::camera`)
- 4 MB PSRAM as an `esp-alloc` heap; `psram_buffer` for long-lived buffers
- `flash_led` (`GPIO4`, high = on) and `red_led` (`GPIO33`, low = on)
- `sd`: the microSD pins, unconfigured (esp-hal has no SDMMC host)
- `watchdog` (`TIMG1`), `flash`, `wifi` (station, own access point or captive setup mode)

The sensor gets a 10 MHz XVCLK and, on the OV3660, 1x pad drive: on the unit
tested, esp32-camera's 20 MHz with 4x drive dropped a weak Wi-Fi link. The
JPEG frame rate is the same (27.8 fps at SVGA and VGA).

Needs [`ull-drivers-rs`](https://github.com/ullnorse/ull-drivers-rs) checked
out next to this repository until `ull-ov2640` and `ull-ov3660` are published.

See `examples/esp32-cam-stream` for MJPEG over HTTP.

## License

MIT
