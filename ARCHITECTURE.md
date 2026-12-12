## Architecture

This repository exists to own the ESP32 stack we actually use and to stop
rewriting the same bring-up code in every project.

The architecture should optimize for:

- explicit ownership of the stack
- logical code placement
- low duplication across ESP32 projects
- direct escape hatches when the convenience path is not enough

## Layers

The crate layout should follow this dependency direction:

```text
drivers -> generic only
core -> hardware-free logic (ull-esp-core), host-testable
platform -> ESP mechanics
board -> BSP on top of platform
app -> product policy and behavior
```

Allowed dependencies:

```text
drivers:  depends on embedded-hal traits and generic support crates only
platform: depends on drivers, esp-hal, embassy, esp-radio, esp-rtos, etc.
board:    may depend on platform and drivers
app:      may depend on board, platform, and drivers
```

Forbidden dependencies:

- `platform` must not depend on `board`
- `drivers` must not depend on `platform`, `board`, or app code
- `board` must not contain product policy

## Layer Responsibilities

### Drivers

Reusable chip and module drivers.

- own protocol-level behavior
- use `embedded-hal` or `embedded-hal-async`
- no ESP-specific code
- no board-specific assumptions

Examples:

- `ull-sht3x`
- `ull-ssd1306`

### Platform

Reusable ESP32 stack mechanics.

- runtime startup
- Wi-Fi bring-up
- network stack setup
- shared bus helpers
- flash and OTA mechanics
- reusable storage and peripheral helpers

This layer is board-agnostic. It should know how the ESP stack works, not what
physical board is attached.

`fleet` is the one composed service here: the client for the ull-fleet
protocol (check-in, update, health confirmation). The protocol is shared by
every device that reports to the server, so it lives in one place; apps decide
which metrics to report and when to start the agent. Its wire format and
parsing are in `ull-esp-core::fleet`, tested on the host.

`ull-esp-platform` is the crate that should own this role.

### Board

Board support package for a physical board.

- pin mapping
- onboard peripherals
- LED polarity and board-specific semantics
- default peripheral assignments
- board-specific convenience composition on top of `platform`

In this workspace, board crates live under `boards/` even though they are still
normal Cargo packages.

This crate should be allowed to depend on `platform`.

That is the main architectural decision: the board crate is not just a pile of
HAL pin aliases. It is a BSP for the stack we actually use.

Board crates should still expose direct escape hatches when needed. Convenience
is good, but it must not trap the app in a closed abstraction.

### App

Product logic and policy.

- task topology
- endpoint selection
- retry policy
- credentials and config source
- telemetry format
- OTA policy
- product-specific workflows

The app composes the board and platform layers, but it should not need to own
generic ESP bring-up code.

## Code Placement Rule

When deciding where code belongs, ask one question:

> Is this true because of the ESP stack, because of the physical board, or
> because of this product?

- ESP stack truth -> `platform`
- board truth -> `board`
- product truth -> `app`

## Design Rules

- prefer explicit resource structs over framework-style global managers
- keep defaults, but do not hardcode policy as the only path
- keep convenience APIs configurable when defaults are not enough
- keep app behavior and retry logic out of the lower layers
- split crates by dependency boundaries, not by aesthetics

## API Conventions

- prefer module-qualified APIs over crate-root re-exports for platform modules
- keep simple peripheral bring-up close to `esp-hal`: accept HAL `Config` types and return HAL peripheral and config error types
- use `init_*` for HAL-default convenience constructors and `init_*_with_config` when the caller provides a HAL config explicitly
- keep platform helpers board-agnostic; board crates own default pin mapping and convenience composition
- reserve repo-owned config and error types for composed services that do more than one simple HAL peripheral bring-up step

## Implications For This Repo

1. `ull-esp-platform` is the ESP stack crate for this repo (`esp-hal 1.3`, `esp-rtos 0.5`, `esp-radio 1.0-rc`, `esp-bootloader-esp-idf 0.7`)
2. each physical board has its own BSP crate, and the chip is chosen by the board crate through `ull-esp-platform` features (`esp32`, `esp32c3`, `esp32c6`, `esp32s3`)
3. board crates live under `boards/`: `ull-esp-board-devkit-v1` (ESP32), `ull-esp-board-c3-supermini` (ESP32-C3), `ull-esp-board-pocket` (ESP32-C6) and `ull-esp-board-s3-devkitc` (ESP32-S3)
4. board crates may compose platform defaults, while still leaving room for caller-provided configuration and unmapped pins via `take_board!`
5. compile-time app metadata and device defaults (`firmware_app_desc!`, `built_in_settings!`, `built_in_update_key!`) expand at the app crate call site, keeping `ull-esp-core`, `ull-esp-platform`, and `boards/*` independent of host files and publishable to crates.io via `release-plz`
6. examples keep product policy, task topology, `build.rs` environment export, and `jumperwire` circuit/simulation tests
7. reusable ESP mechanics belong in `platform`, not in examples

## Non-Goals

- a giant framework crate that hides the hardware model
- fake ownership created by wrapping every third-party type
- a strict HAL-only board layer that forces repeated app boilerplate
