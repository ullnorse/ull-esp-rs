# ull-esp-rs

Personal ESP32 support workspace for `esp-hal` + `esp-rtos` + `embassy` projects.

For the current design direction, see [`ARCHITECTURE.md`](./ARCHITECTURE.md).

This repository sits between app code and device drivers:

- `ull-drivers-rs` owns reusable chip and module drivers (from crates.io `0.1`)
- `ull-esp-rs` owns ESP32 runtime, Wi-Fi, board, flash, and OTA setup (all 6 published crates live on crates.io at `0.1.0`; only the unpublished ESP32-CAM board and example need a sibling checkout, see below)
- app repositories own task topology and product logic

## The `ull` Stack

```text
write once ──► cargo sim (jumperwire.dev) ──► jumperwire test ──► cargo run (espflash) ──► ull-fleet-rs
```

| Layer | Project | Role |
|---|---|---|
| Drivers | [`ull-drivers-rs`](https://github.com/ullnorse/ull-drivers-rs) | 9 `no_std` `embedded-hal-async` 1.0 sensor & display crates on crates.io (`0.1`) |
| Signal DSP | [`ull-dsp-rs`](https://github.com/ullnorse/ull-dsp-rs) | Pure `no_std` signal processing (zero HAL or driver dependencies) |
| ESP32 platform & BSPs | **`ull-esp-rs`** (this repo) | `ull-esp-core`, `ull-esp-platform`, and board crates (`c3-supermini`, `s3-devkitc`, `pocket`, `devkit-v1`) on crates.io (`0.1`); `cargo {c3,c6,s3}-sim` and `cargo {c3,c6,s3}-run` run the same ELF |
| Hardware & app logic | [`ull-pocket`](https://github.com/ullnorse/ull-pocket) | Open-hardware ESP32-C6 pocket environment meter (KiCad + `pocket-logic`/`pocket-ui`) |
| Fleet & OTA | [`ull-fleet-rs`](https://github.com/ullnorse/ull-fleet-rs) | Self-hosted fleet telemetry + Ed25519-signed OTA server & Leptos UI |
| Serial tool | [`rustcom`](https://github.com/ullnorse/rustcom) | Cross-platform graphical serial terminal |
| Simulator | [`jumperwire.dev`](https://jumperwire.dev) | Browser & CLI ESP32-C3/C6/S3 + analog circuit simulator (`cargo sim` & `jumperwire test`) |

## Goals

- make new ESP32 projects faster to start
- keep an Arduino-like happy path without hiding raw control
- standardize the repetitive runtime and Wi-Fi setup
- keep board-specific code separate from generic ESP32 support
- avoid framework-style abstractions that fight the hardware model

## Workspace Layout

```text
ull-esp-rs/
├── crates/
│   ├── ull-esp-core/
│   └── ull-esp-platform/
├── boards/
│   ├── esp32-cam/
│   ├── esp32-devkit-v1/
│   ├── esp32c3-supermini/
│   ├── esp32s3-devkitc-1/
│   └── ull-pocket/
└── examples/
    ├── blinky/
    ├── c3-blinky/
    ├── esp32-cam-stream/
    ├── http-ota/
    ├── max30101-raw/
    ├── oled-demo/
    ├── ota-layout/
    ├── pocket-hello/
    ├── round-clock/
    ├── s3-fleet-node/
    ├── sht3x-ssd1306/
    └── ull-pocket/
```

`boards/esp32-cam` contains `ull-esp-board-esp32-cam` (not published: it uses
`ull-ov2640` and `ull-ov3660` from a sibling `ull-drivers-rs` checkout);
`boards/esp32-devkit-v1` contains the Cargo package `ull-esp-board-devkit-v1`;
`boards/esp32c3-supermini` contains `ull-esp-board-c3-supermini`;
`boards/esp32s3-devkitc-1` contains `ull-esp-board-s3-devkitc`;
`boards/ull-pocket` contains `ull-esp-board-pocket`.

## Workspace Packages

All six library and board crates are published on crates.io at `0.1.0`:

| Crate | Role | crates.io |
|---|---|---|
| `ull-esp-core` | Hardware-free logic (otadata rules, image header and app descriptor checks, OTA signature verification, HTTP response parsing, fleet check-in protocol, restart notes). Builds and tests on the host. | [![Crates.io](https://img.shields.io/crates/v/ull-esp-core.svg)](https://crates.io/crates/ull-esp-core) |
| `ull-esp-platform` | Reusable runtime, Wi-Fi, flash, OTA, fleet agent, restart reasons, watchdog, and peripheral helpers for ESP32 / C3 / C6 / S3 projects using Embassy. | [![Crates.io](https://img.shields.io/crates/v/ull-esp-platform.svg)](https://crates.io/crates/ull-esp-platform) |
| `ull-esp-board-devkit-v1` | ESP32 DevKit V1 board mapping and convenience helpers built on `ull-esp-platform`. | [![Crates.io](https://img.shields.io/crates/v/ull-esp-board-devkit-v1.svg)](https://crates.io/crates/ull-esp-board-devkit-v1) |
| `ull-esp-board-c3-supermini` | ESP32-C3 SuperMini board mapping (`GPIO0..=10`, `GPIO20`, `GPIO21`, BOOT on `GPIO9`, active-low LED on `GPIO8`, default I2C0 and FSPI SPI2) matching `jumperwire`'s `c3-supermini` layout. | [![Crates.io](https://img.shields.io/crates/v/ull-esp-board-c3-supermini.svg)](https://crates.io/crates/ull-esp-board-c3-supermini) |
| `ull-esp-board-s3-devkitc` | ESP32-S3-DevKitC-1 clone pin map, BOOT button, RGB LED, default I2C0 (`GPIO8`/`9`), default SPI2 (`GPIO10..=13`), Wi-Fi and setup mode. Runs `max30101-raw`, `round-clock`, and `s3-fleet-node`. | [![Crates.io](https://img.shields.io/crates/v/ull-esp-board-s3-devkitc.svg)](https://crates.io/crates/ull-esp-board-s3-devkitc) |
| `ull-esp-board-pocket` | `ull-pocket` (ESP32-C6) pin map, buttons, user LED, charger control, e-paper bus, and board firmware rules. | [![Crates.io](https://img.shields.io/crates/v/ull-esp-board-pocket.svg)](https://crates.io/crates/ull-esp-board-pocket) |

## Chips & Simulator

`ull-esp-platform` builds for the ESP32 (`esp32` feature), ESP32-C3 (`esp32c3`),
ESP32-C6 (`esp32c6`) and ESP32-S3 (`esp32s3`); each board crate turns on its
chip. Build one board's crates at a time. ESP32 crates use the default target;
ESP32-C3, ESP32-C6 and ESP32-S3 crates go through the aliases in
`.cargo/config.toml`:

```bash
cargo build --release -p sht3x-ssd1306      # ESP32
cargo c3-build --release -p c3-blinky       # ESP32-C3
cargo c6-build --release -p ull-pocket      # ESP32-C6
cargo s3-build --release -p round-clock     # ESP32-S3
```

For interactive simulation in [`jumperwire`](https://jumperwire.dev), use the
`c3-sim`, `c6-sim`, and `s3-sim` aliases (`runner = "jumperwire run --open"`),
and flash real silicon with `c3-run`, `c6-run`, and `s3-run` (`espflash`) using
the exact same ELF. You can also run the headless circuit + firmware test suites
with `jumperwire test`:

Live browser demos:
- **ESP32-C6 `ull-pocket`** (e-paper, SHT40, BMP580, MAX17048, LIS2DW12) — [Try it in jumperwire.dev](https://jumperwire.dev/app#l=eyJicmVhZGJvYXJkcyI6W3siaWQiOjEsInR5cGUiOiJmdWxsIn1dLCJib2FyZCI6eyJjb2wiOjEsImNoaXAiOiJjNiJ9LCJwYXJ0cyI6W3siaWQiOiJlcGQxIiwia2luZCI6ImVwYXBlcl9zc2QxNjgxIiwicGlucyI6WyJqMzIiLCJqMzkiXSwicGFyYW1zIjp7fX0seyJpZCI6InUxIiwia2luZCI6InNodDQwIiwicGlucyI6WyJhNDgiLCJhNDUiXSwicGFyYW1zIjp7ImNlbHNpdXMiOjIyLjUsImFkZHJlc3MiOjY4LCJodW1pZGl0eSI6NDUuMH19LHsiaWQiOiJ1MiIsImtpbmQiOiJibXA1ODAiLCJwaW5zIjpbImE1MiIsImE0OSJdLCJwYXJhbXMiOnsiY2Vsc2l1cyI6MjIuNSwiYWRkcmVzcyI6NzAsImhwYSI6MTAxMy4wfX0seyJpZCI6InUzIiwia2luZCI6Im1heDE3MDQ4IiwicGlucyI6WyJhNTYiLCJhNTMiXSwicGFyYW1zIjp7ImFkZHJlc3MiOjU0LCJjZWxsX3YiOjMuODV9fSx7ImlkIjoidTQiLCJraW5kIjoibGlzMmR3MTIiLCJwaW5zIjpbImE2MCIsImE1NyJdLCJwYXJhbXMiOnsiYWRkcmVzcyI6MjV9fSx7ImlkIjoiZG4iLCJraW5kIjoiYnV0dG9uIiwicGlucyI6WyJlMTgiLCJmMjAiXSwicGFyYW1zIjp7fX0seyJpZCI6Im9rIiwia2luZCI6ImJ1dHRvbiIsInBpbnMiOlsiZTIyIiwiZjI0Il0sInBhcmFtcyI6e319LHsiaWQiOiJ1cCIsImtpbmQiOiJidXR0b24iLCJwaW5zIjpbImUyNiIsImYyOCJdLCJwYXJhbXMiOnt9fSx7ImlkIjoicjEiLCJraW5kIjoicmVzaXN0b3IiLCJwaW5zIjpbImIzMCIsImIzNCJdLCJwYXJhbXMiOnsib2htcyI6MTAwMC4wfX0seyJpZCI6InJlZCIsImtpbmQiOiJsZWQiLCJwaW5zIjpbImMzNCIsImMzNSJdLCJwYXJhbXMiOnsiY29sb3IiOiJyZWQifX0seyJpZCI6InIyIiwia2luZCI6InJlc2lzdG9yIiwicGlucyI6WyJiMzciLCJiNDEiXSwicGFyYW1zIjp7Im9obXMiOjQ3MC4wfX0seyJpZCI6ImJsdWUiLCJraW5kIjoibGVkIiwicGlucyI6WyJjNDEiLCJjNDIiXSwicGFyYW1zIjp7ImNvbG9yIjoiYmx1ZSJ9fSx7ImlkIjoicjMiLCJraW5kIjoicmVzaXN0b3IiLCJwaW5zIjpbIlQrMTgiLCJiMTgiXSwicGFyYW1zIjp7Im9obXMiOjEwMDAwLjB9fSx7ImlkIjoicjQiLCJraW5kIjoicmVzaXN0b3IiLCJwaW5zIjpbIlQrMjIiLCJiMjIiXSwicGFyYW1zIjp7Im9obXMiOjEwMDAwMC4wfX0seyJpZCI6InI1Iiwia2luZCI6InJlc2lzdG9yIiwicGlucyI6WyJUKzI3IiwiYjI2Il0sInBhcmFtcyI6eyJvaG1zIjoxMDAwMDAuMH19XSwid2lyZXMiOlt7ImlkIjoidzEiLCJhIjoiYTEiLCJiIjoiVC0zIiwiY29sb3IiOiJibGFjayIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3MiIsImEiOiJhMTUiLCJiIjoiVCsxNSIsImNvbG9yIjoicmVkIiwic3R5bGUiOiJmbGF0In0seyJpZCI6InczIiwiYSI6ImoxIiwiYiI6IkItMyIsImNvbG9yIjoiYmxhY2siLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzQiLCJhIjoiVCs2MSIsImIiOiJCKzYxIiwiY29sb3IiOiJyZWQifSx7ImlkIjoidzUiLCJhIjoiYTIwIiwiYiI6IlQtMjEiLCJjb2xvciI6ImJsYWNrIiwic3R5bGUiOiJmbGF0In0seyJpZCI6Inc2IiwiYSI6ImEyNCIsImIiOiJULTIzIiwiY29sb3IiOiJibGFjayIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3NyIsImEiOiJhMjgiLCJiIjoiVC0yOCIsImNvbG9yIjoiYmxhY2siLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzgiLCJhIjoiajUiLCJiIjoiajE4IiwiY29sb3IiOiJ3aGl0ZSIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3OSIsImEiOiJhMTAiLCJiIjoiYTIyIiwiY29sb3IiOiJ3aGl0ZSJ9LHsiaWQiOiJ3MTAiLCJhIjoiYTEzIiwiYiI6ImEyNiIsImNvbG9yIjoid2hpdGUifSx7ImlkIjoidzExIiwiYSI6ImEzMCIsImIiOiJUKzMxIiwiY29sb3IiOiJyZWQiLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzEyIiwiYSI6ImEzNyIsImIiOiJUKzM3IiwiY29sb3IiOiJyZWQiLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzEzIiwiYSI6ImE3IiwiYiI6ImEzNSIsImNvbG9yIjoib3JhbmdlIn0seyJpZCI6IncxNCIsImEiOiJhNCIsImIiOiJhNDIiLCJjb2xvciI6InB1cnBsZSJ9LHsiaWQiOiJ3MTUiLCJhIjoiajciLCJiIjoiaTMyIiwiY29sb3IiOiJncmF5In0seyJpZCI6IncxNiIsImEiOiJqOCIsImIiOiJpMzMiLCJjb2xvciI6InB1cnBsZSJ9LHsiaWQiOiJ3MTciLCJhIjoiajkiLCJiIjoiaTM0IiwiY29sb3IiOiJncmVlbiJ9LHsiaWQiOiJ3MTgiLCJhIjoiajEwIiwiYiI6ImkzNSIsImNvbG9yIjoib3JhbmdlIn0seyJpZCI6IncxOSIsImEiOiJqMTEiLCJiIjoiaTM2IiwiY29sb3IiOiJ5ZWxsb3cifSx7ImlkIjoidzIwIiwiYSI6ImoxMiIsImIiOiJpMzciLCJjb2xvciI6ImJsdWUifSx7ImlkIjoidzIxIiwiYSI6ImkzOCIsImIiOiJCLTM3IiwiY29sb3IiOiJibGFjayIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3MjIiLCJhIjoiaTM5IiwiYiI6IkIrMzkiLCJjb2xvciI6InJlZCIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3MjMiLCJhIjoiYTYiLCJiIjoiYjQ1IiwiY29sb3IiOiJibHVlIn0seyJpZCI6IncyNCIsImEiOiJhNSIsImIiOiJiNDYiLCJjb2xvciI6InllbGxvdyJ9LHsiaWQiOiJ3MjUiLCJhIjoiYzQ1IiwiYiI6ImI0OSIsImNvbG9yIjoiYmx1ZSIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3MjYiLCJhIjoiZTQ2IiwiYiI6ImQ1MCIsImNvbG9yIjoieWVsbG93Iiwic3R5bGUiOiJmbGF0In0seyJpZCI6IncyNyIsImEiOiJjNDkiLCJiIjoiYjUzIiwiY29sb3IiOiJibHVlIiwic3R5bGUiOiJmbGF0In0seyJpZCI6IncyOCIsImEiOiJlNTAiLCJiIjoiZDU0IiwiY29sb3IiOiJ5ZWxsb3ciLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzI5IiwiYSI6ImM1MyIsImIiOiJiNTciLCJjb2xvciI6ImJsdWUiLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzMwIiwiYSI6ImU1NCIsImIiOiJkNTgiLCJjb2xvciI6InllbGxvdyIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3MzEiLCJhIjoiYjQ3IiwiYiI6IlQtNDciLCJjb2xvciI6ImJsYWNrIiwic3R5bGUiOiJmbGF0In0seyJpZCI6InczMiIsImEiOiJiNDgiLCJiIjoiVCs0OCIsImNvbG9yIjoicmVkIiwic3R5bGUiOiJmbGF0In0seyJpZCI6InczMyIsImEiOiJiNTEiLCJiIjoiVC01MSIsImNvbG9yIjoiYmxhY2siLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzM0IiwiYSI6ImI1MiIsImIiOiJUKzUyIiwiY29sb3IiOiJyZWQiLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzM1IiwiYSI6ImI1NSIsImIiOiJULTU1IiwiY29sb3IiOiJibGFjayIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3MzYiLCJhIjoiYjU2IiwiYiI6IlQrNTciLCJjb2xvciI6InJlZCIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3MzciLCJhIjoiYjU5IiwiYiI6IlQtNTkiLCJjb2xvciI6ImJsYWNrIiwic3R5bGUiOiJmbGF0In0seyJpZCI6InczOCIsImEiOiJiNjAiLCJiIjoiVCs2MCIsImNvbG9yIjoicmVkIiwic3R5bGUiOiJmbGF0In1dLCJncGlvIjp7fX0&fw=c6-pocket&n=c6-ull-pocket)
- **ESP32-S3-DevKitC-1 `round-clock`** (GC9A01 240×240 TFT) — [Try it in jumperwire.dev](https://jumperwire.dev/app#l=eyJicmVhZGJvYXJkcyI6W3siaWQiOjEsInR5cGUiOiJmdWxsIn0seyJpZCI6MiwidHlwZSI6ImZ1bGwiLCJhdCI6WzAsMTkwXX1dLCJib2FyZCI6eyJjb2wiOjQsImNoaXAiOiJzMyIsImJvYXJkIjoiczMtZGV2a2l0Yy0xIiwic3RyYWRkbGUiOnsib24iOjIsImNvbCI6NCwidG9wX3JvdyI6OCwiYm90dG9tX3JvdyI6MX19LCJwYXJ0cyI6W3siaWQiOiJ0ZnQxIiwia2luZCI6ImdjOWEwMV8yNDAiLCJwaW5zIjpbIjI6ZjQ2IiwiMjpmNDAiXSwicGFyYW1zIjp7fX1dLCJ3aXJlcyI6W3siaWQiOiJ3MSIsImEiOiJoNCIsImIiOiJULTQiLCJjb2xvciI6ImJsYWNrIiwic3R5bGUiOiJmbGF0In0seyJpZCI6IncyIiwiYSI6ImgyNCIsImIiOiJUKzI0IiwiY29sb3IiOiJyZWQiLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzMiLCJhIjoiMjplNCIsImIiOiIyOkItNCIsImNvbG9yIjoiYmxhY2siLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzQiLCJhIjoiVCs1NSIsImIiOiIyOkIrNTUiLCJjb2xvciI6InJlZCIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3NSIsImEiOiJULTU3IiwiYiI6IjI6Qi01NyIsImNvbG9yIjoiYmxhY2siLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzYiLCJhIjoiMjpCKzQ2IiwiYiI6IjI6ajQ2IiwiY29sb3IiOiJyZWQiLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzciLCJhIjoiMjpCLTQ1IiwiYiI6IjI6ajQ1IiwiY29sb3IiOiJibGFjayIsInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3OCIsImEiOiJmOCIsImIiOiIyOmo0NCIsImNvbG9yIjoieWVsbG93IiwidmlhIjpbWzEwMCw1MF0sWzMyNSw1MF0sWzMyNSwzNDVdLFs0NjAsMzQ1XV0sInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3OSIsImEiOiJmOSIsImIiOiIyOmo0MyIsImNvbG9yIjoiZ3JlZW4iLCJ2aWEiOltbMTEwLDYwXSxbMzM1LDYwXSxbMzM1LDM0MF1dLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzEwIiwiYSI6ImYxMCIsImIiOiIyOmg0MSIsImNvbG9yIjoiYmx1ZSIsInZpYSI6W1sxMjAsNzBdLFszNTUsNzBdLFszNTUsMzIwXV0sInN0eWxlIjoiZmxhdCJ9LHsiaWQiOiJ3MTEiLCJhIjoiZjIxIiwiYiI6IjI6ZzQwIiwiY29sb3IiOiJvcmFuZ2UiLCJ2aWEiOltbMjMwLDk1XSxbMzY1LDk1XSxbMzY1LDMxMF1dLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzEyIiwiYSI6ImYyMiIsImIiOiIyOmk0MiIsImNvbG9yIjoid2hpdGUiLCJ2aWEiOltbMjQwLDgwXSxbMzQ1LDgwXSxbMzQ1LDMzMF1dLCJzdHlsZSI6ImZsYXQifV0sImdwaW8iOnt9fQ&fw=s3-round_clock&n=S3%20DevKitC-1%20clock)
- **SSD1306 OLED hello** — [Try it in jumperwire.dev](https://jumperwire.dev/app#l=eyJib2FyZCI6eyJjb2wiOjF9LCJwYXJ0cyI6W3siaWQiOiJvbGVkMSIsImtpbmQiOiJvbGVkX3NzZDEzMDYiLCJwaW5zIjpbImUyMyIsImUyNiJdLCJwYXJhbXMiOnsiYWRkcmVzcyI6NjB9fV0sIndpcmVzIjpbeyJpZCI6IncxIiwiYSI6ImEyIiwiYiI6IlQtMiIsImNvbG9yIjoiYmxhY2siLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzIiLCJhIjoiYTMiLCJiIjoiVCszIiwiY29sb3IiOiJyZWQiLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzMiLCJhIjoiYTIzIiwiYiI6IlQtMjMiLCJjb2xvciI6ImJsYWNrIiwic3R5bGUiOiJmbGF0In0seyJpZCI6Inc0IiwiYSI6ImEyNCIsImIiOiJUKzI1IiwiY29sb3IiOiJyZWQiLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzUiLCJhIjoiaTUiLCJiIjoiYjI1IiwiY29sb3IiOiJ5ZWxsb3ciLCJ2aWEiOltbMTUwLDE0MF0sWzE1MCw1MF1dLCJzdHlsZSI6ImZsYXQifSx7ImlkIjoidzYiLCJhIjoiaTQiLCJiIjoiYzI2IiwiY29sb3IiOiJibHVlIiwidmlhIjpbWzYwLDE1MF0sWzE2MCwxNTBdLFsxNjAsNjBdXSwic3R5bGUiOiJmbGF0In1dLCJncGlvIjp7fX0&fw=esp-hal-oled_hello&n=SSD1306%20OLED)

```bash
jumperwire test examples/c3-blinky/jumperwire-test.toml
jumperwire test examples/pocket-hello/jumperwire-test.toml
jumperwire test examples/ull-pocket/jumperwire-test.toml
jumperwire test examples/round-clock/jumperwire-test.toml
```

The OTA bootloaders in `examples/ota-layout` are built for ESP32 and ESP32-S3.

## API Direction

The intended shape is explicit parts over framework-style wrappers:

- `ull-esp-platform` owns generic ESP bring-up under module-qualified APIs like `runtime`, `wifi`, `flash`, `ota`, `i2c`, `spi`, `uart`, `config`, and `error`.
- Each board crate owns its pin map and board-specific convenience composition on top of `ull-esp-platform`.

All board crates have the same shape:

- `Board` has one public field per board resource (`watchdog`, `flash`,
  `wifi`, `i2c0`, `boot_button`, LEDs, ...). Using a field moves it, so taking
  a resource twice is a compile error, not a runtime check.
- Buses are held unconfigured and turned into HAL drivers by the app:
  `into_async()`, `into_async_with_config(config)`, `into_shared()`.
- Board-owned devices (LEDs, buttons, charger) are set up when the board is
  built, so they are in a known state from boot.
- `pins.rs` names every mapped pin as a type alias.
- The async runtime belongs to the platform, not the board.

`Board::init()` keeps only the peripherals the board maps and starts the
runtime; use `take_board!` when the app needs others:

```rust
let peripherals = esp_hal::init(Board::default_config());
ull_esp_platform::runtime::init_default_heap();
ull_esp_platform::runtime::start(peripherals.TIMG0);
let board = ull_esp_board_devkit_v1::take_board!(peripherals); // `Board::init()` does all of this
let adc = peripherals.ADC1; // not mapped by the board, still usable

let i2c_bus = board.i2c0.into_shared()?;
let spi = board.spi2.into_async()?;
let spi_cs = board.spi2_cs.into_output();
let uart = board.uart2.into_async()?;

let wifi_config = ull_esp_platform::config::WifiConfig::new("ssid", "password");
let wifi = board.wifi.into_station(spawner, &wifi_config)?;
```

Board defaults: I2C0 runs at 400 kHz (`into_async_with_config` for 100 kHz
parts; ull-pocket always runs 100 kHz), and `into_station` reserves 3 sockets
(`into_station_with` takes your own `WifiStackResources<N>`).

Crash recovery: linking `ull-esp-platform` installs a panic handler that logs,
keeps the panic message in RTC memory and resets the device.
`board.watchdog.start(spawner, &PULSES)` reboots when a watched task stops
reporting progress, and the hardware watchdog resets the chip when no task runs.
`ull_esp_platform::restart::last()` tells the next boot why it happened; the
fleet agent reports it.

Settings: `ull_esp_platform::settings::load` reads the Wi-Fi name, password and
fleet server URL saved in the `nvs` partition, falling back to the ones built
into the firmware. With none, or after the BOOT button is held for 3 seconds
(`board.boot_button.watch_for_setup`), or after 5 minutes without Wi-Fi
(`wifi.watch_for_setup`), the board restarts into setup mode
(`board.wifi.run_setup`): it opens the open network `ull-setup-xxxx` (the last four
hex digits of its MAC), and a phone that joins it is shown a page to enter the
settings. Saving restarts the board with them; setup mode also restarts after
10 minutes without a request.

Lower-level platform helpers remain available under module-qualified paths such as `ull_esp_platform::i2c::init_i2c`, `ull_esp_platform::spi::init_spi`, and `ull_esp_platform::uart::init_uart`.

## Examples

- `examples/blinky`: smallest ESP32 DevKit V1 smoke test for runtime startup and the status LED.
- `examples/c3-blinky`: ESP32-C3 SuperMini blinky smoke test (`GPIO0` breadboard LED + `GPIO8` onboard status LED), with `board.json` and `jumperwire-test.toml`.
- `examples/pocket-hello`: first power-up test for ull-pocket (ESP32-C6): buttons, user LED, USB power and wake lines, with `board.json` and `jumperwire-test.toml`.
- `examples/ull-pocket`: unified ull-pocket (ESP32-C6) firmware on `ull-esp-board-pocket` + `pocket-logic` + `pocket-ui`: reads SHT40, BMP580, MAX17048 and LIS2DW12 on I2C0, renders screens onto the SSD1681 1.54" e-paper (`ull-ssd1681`), handles UP/OK/DN buttons and deep sleep, with `board.json` and `jumperwire-test.toml`.
- `examples/oled-demo`: dual-core SSD1306 I2C scene reel on the ESP32 DevKit V1 (`ull-ssd1306`).
- `examples/max30101-raw`: raw red/IR samples of a MAX30101 (Heart rate 4 click) as CSV over the console, on the ESP32-S3-DevKitC-1 (`ull-max30101`).
- `examples/s3-fleet-node`: ESP32-S3 fleet node: Wi-Fi check-ins reporting uptime, signed OTA updates with bootloader rollback, BOOT-held setup mode. No sensor.
- `examples/sht3x-ssd1306`: fleet node: SHT3x readings on an SSD1306 and reported to the ull-fleet server, with signed OTA updates.
- `examples/http-ota`: the fleet agent alone (heartbeats and OTA), no sensors.
- `examples/round-clock`: analog clock on a 1.28" round GC9A01 TFT over SPI (`ull-gc9a01`), on the ESP32-S3-DevKitC-1, with `board.json` and `jumperwire-test.toml`.
- `examples/ota-layout`: bootloaders and partition table for the OTA examples, first-flash and update-image commands, install checks.

## Fleet agent

`ull_esp_platform::fleet::Agent` talks to
[ull-fleet-rs](https://github.com/ullnorse/ull-fleet-rs): it checks in every
30 s with firmware identity, Wi-Fi signal and the latest metrics, installs an
update when the server offers one, and confirms or rolls back the new image.

```rust
ull_esp_platform::firmware_app_desc!(); // version and secure_version per build

static METRICS: FleetMetrics = FleetMetrics::new();

fleet::start(
    spawner,
    stack,
    flash,
    settings.server_url.as_str(),
    ull_esp_platform::built_in_update_key!(),
    &ESP_APP_DESC,
    &METRICS,
)?;
METRICS.set("temperature_c", 21.5);
```

`built_in_update_key!()` reads `OTA_PUBLIC_KEY` exported by the app's
`build.rs` (see Shared configuration below). For another key or your own task,
build a `fleet::Agent` and call `run` on it.

`firmware_app_desc!` needs `export_firmware_identity()` from
`examples/build_support.rs` in the crate's `build.rs`.

## Shared configuration

The Wi-Fi network, fleet server and update key live in one file for every
project: `~/.config/ull-esp/device.env` (template: `device.env.example`; another
path with `ULL_ESP_CONFIG`). Apps that use them call `export_device_env()` from
`examples/build_support.rs` in their own `build.rs` (`ull-esp-platform` itself
has no host config dependency); a variable set in the environment wins for one
build. `ull_esp_platform::built_in_settings!()` and
`ull_esp_platform::built_in_update_key!()` read the values at the app site, and
settings saved on a board win over them.

## A new app

`main.rs` is the same in every app; the app's own code goes in `app::run`:

```rust
#![no_std]
#![no_main]

use embassy_executor::Spawner;

mod app;

ull_esp_platform::firmware_app_desc!();

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    ull_esp_platform::runtime::run_app(spawner, app::run).await
}
```

`run_app` starts logging and, when `app::run` returns an error, logs it and
resets the device. See `examples/sht3x-ssd1306/src/app.rs` for an app with
settings, setup mode, Wi-Fi, updates and sensors.

All `ull-*` driver crates (`ull-bmp580`, `ull-gc9a01`, `ull-lis2dw12`, `ull-max17048`,
`ull-max30101`, `ull-sht3x`, `ull-sht4x`, `ull-ssd1306`, `ull-ssd1681`) are pulled from
crates.io (`"0.1"`). The exception is the unpublished `ull-ov2640` and
`ull-ov3660`, which `boards/esp32-cam` takes by path: until they are on
crates.io the workspace builds only with `ull-drivers-rs` checked out next
to this repository (`../ull-drivers-rs`), because Cargo resolves every
member's dependencies.

## Prerequisites

- the checked-in Rust toolchain channel is `esp` (`rust-version = "1.100"`; source `~/export-esp.sh` for Xtensa `esp32` / `esp32s3` builds)
- the checked-in Cargo config builds for `xtensa-esp32-none-elf` by default and enables `build-std = ["alloc", "core"]`
- `examples/http-ota`, `examples/s3-fleet-node`, and `examples/sht3x-ssd1306` read `~/.config/ull-esp/device.env` when present (see Shared configuration)

## Commands

```bash
# everything below plus rustfmt and clippy (warnings are errors) for each chip
scripts/check.sh

# host unit tests for hardware-free logic (otadata, signatures, settings, HTTP, setup)
cargo +stable test -p ull-esp-core --target x86_64-unknown-linux-gnu

# build all four chip targets (source ~/export-esp.sh for Xtensa)
cargo build --release -p blinky -p http-ota -p oled-demo -p sht3x-ssd1306
cargo c3-build --release -p c3-blinky
cargo c6-build --release -p pocket-hello -p ull-pocket
cargo s3-build --release -p round-clock -p s3-fleet-node -p max30101-raw
```

The Xtensa-only rustflags live under `[target.xtensa-esp32-none-elf]` in
`.cargo/config.toml`, and stable Cargo ignores the `[unstable]` build-std
table, so host builds of `ull-esp-core` work from the workspace root.
