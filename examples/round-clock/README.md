# round-clock

An analog clock on a round 1.28" 240 x 240 GC9A01 TFT, on an
ESP32-S3-DevKitC-1 (see `boards/esp32s3-devkitc-1`). It is the real-hardware
counterpart of jumperwire's simulated ESP32-C3 round clock: the same
`ull-gc9a01` driver, the same drawing (`src/clock_face.rs`, copied unchanged),
the same start time (10:08:00) and console lines, so screen and simulator can be
compared side by side. No Wi-Fi, no updates.

Wiring, flashing and what to check on first power-up: [`WIRING.md`](./WIRING.md).

```sh
cargo s3-build --release -p round-clock
jumperwire test examples/round-clock/jumperwire-test.toml
```
