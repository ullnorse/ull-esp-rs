#!/bin/sh
# Every check, in the order CI should run them: rustfmt, host tests, then clippy
# (warnings are errors) for each chip. The chip features of ull-esp-platform
# exclude each other, so "each feature" is the whole feature powerset that
# builds; every board and example is linted with the chip its board picks.
# Xtensa chips need `. ~/export-esp.sh` first.
set -eu
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo +stable test -p ull-esp-core --target x86_64-unknown-linux-gnu
cargo +stable clippy -p ull-esp-core --target x86_64-unknown-linux-gnu --all-targets -- -D warnings
cargo clippy -p ull-esp-platform --features esp32 -- -D warnings
cargo c3-clippy -p ull-esp-platform --features esp32c3 -- -D warnings
cargo c6-clippy -p ull-esp-platform --features esp32c6 -- -D warnings
cargo s3-clippy -p ull-esp-platform --features esp32s3 -- -D warnings
cargo clippy -p ull-esp-board-devkit-v1 -p ull-esp-board-esp32-cam \
  -p blinky -p http-ota -p oled-demo -p sht3x-ssd1306 -p esp32-cam-stream -- -D warnings
cargo c3-clippy -p ull-esp-board-c3-supermini -p c3-blinky -- -D warnings
cargo c6-clippy -p ull-esp-board-pocket -p pocket-hello -p ull-pocket -- -D warnings
cargo s3-clippy -p ull-esp-board-s3-devkitc -p round-clock -p s3-fleet-node -p max30101-raw -- -D warnings
