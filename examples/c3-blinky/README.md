# c3-blinky

Smallest ESP32-C3 SuperMini smoke test: starts the async runtime and toggles
both an external breadboard LED on `GPIO0` (`board.json`: 330 Ohm + red LED to
GND) and the onboard blue status LED on `GPIO8` every 500 ms.

```sh
# Build and test headless in jumperwire
cargo c3-build --release -p c3-blinky
jumperwire test examples/c3-blinky/jumperwire-test.toml

# Flash and monitor real hardware
cargo c3-run --release -p c3-blinky
```
