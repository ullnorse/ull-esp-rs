#!/usr/bin/env bash
# Rebuilds the rollback bootloader for one chip:
#
#   bootloader/build.sh [esp32|esp32s3]     (default esp32)
#
# Writes ../bootloader.bin (esp32) or ../bootloader-esp32s3.bin.
# Needs ESP-IDF v5.5.1 exported (`. $IDF_PATH/export.sh`).
set -euo pipefail
cd "$(dirname "$0")"
target=${1:-esp32}
case $target in
    esp32) out=../bootloader.bin ;;
    esp32s3) out=../bootloader-$target.bin ;;
    *) echo "usage: build.sh [esp32|esp32s3]" >&2; exit 2 ;;
esac
# One build directory and sdkconfig per chip, so switching target never mixes them.
export SDKCONFIG=$PWD/sdkconfig.$target
idf.py -B "build-$target" set-target "$target" >/dev/null
idf.py -B "build-$target" bootloader
cp "build-$target/bootloader/bootloader.bin" "$out"
