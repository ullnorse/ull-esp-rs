# ull-esp-core

Hardware-free `no_std` core logic for [`ull-esp-rs`](https://github.com/ullnorse/ull-esp-rs), buildable and unit-tested on the host:

- ESP-IDF `otadata` slot selection and sequence CRC-32 (`otadata`)
- ESP-IDF image header and `EspAppDesc` validation (`image`)
- Ed25519 OTA digest signature verification (`signature`)
- Dual-slot flash device settings encoding and validation (`settings`)
- Captive setup portal DHCP, DNS, HTML page, and form parser (`setup`)
- Minimal HTTP/1.1 request and response header parsing (`http`)
- `ull-fleet` check-in JSON wire format (`fleet`)
- RTC-persistent restart note encoding (`restart`)
- Const/runtime hex codecs (`hex`)

## Host tests

```sh
cargo +stable test -p ull-esp-core --target x86_64-unknown-linux-gnu
```

## License

MIT
