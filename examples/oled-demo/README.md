# oled-demo

A 30-second reel on a 128x64 SSD1306 over I2C, looping. "ullnorse"
assembles from particles, holds with an underline, subtitle and sparkles,
then explodes into a star warp. After that: a tunnel, a Gouraud-shaded torus
with a z-buffer, plasma, metaballs, Game of Life at one generation per frame,
a point cloud morphing sphere -> cube -> torus, and fire rising off the logo.
BOOT restarts the reel after a short black gap, so you can start filming on
the cut. The shot list is in `src/reel.rs`.

Wiring: ESP32 DevKit V1, panel on I2C0 (SDA GPIO21, SCL GPIO22), address 0x3C.

## How it gets ~120 fps

- **Two cores.** Core 1 renders frame N+1 while core 0 streams frame N; the
  renderer is never more than one frame ahead (`src/frame.rs`).
- **Overclocked I2C.** At boot core 0 tries 2.0, 1.7, 1.4, ... MHz and keeps
  the first clock that sends 40 frames without a bus error. The SSD1306 is
  rated for 400 kHz; the module tested here runs at 1.4 MHz. Stronger
  pull-ups (2.2 kOhm) may get a higher clock to pass.
- **Fast panel scan.** The panel oscillator is set to its top value (0xD5 0xF0).
- **Gray from 1 bit.** Scenes draw 8-bit gray; an 8x8 Bayer matrix dithers it.
- **No float division in hot loops.** The ESP32 FPU has no divide
  instruction; metaballs use a reciprocal table (59 ms -> 9 ms per frame).

At 1.4 MHz the bus is the limit (~8 ms per full frame); every scene renders
in 2-9 ms.

## Flash

```sh
. ~/export-esp.sh
cargo run --release -p oled-demo
```

## Filming

Film at 60 fps or more with a short exposure. Slower shutters blur the
dither; at 30 fps the 120 Hz panel can show rolling bands.
