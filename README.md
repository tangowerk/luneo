# luneo-beam

Turns a Raspberry Pi 4 into a network display for [luneo](https://github.com/tangowerk/luneo): CRTs at 15 kHz RGB
over SCART (Pi2SCART) and HDMI displays. Bare metal Rust, no operating system.

Early development: the kernel boots, logs over UART and shows a test pattern. No network yet.

- `crates/proto`: the wire protocol (`no_std`, no allocation), used by sender and receiver
- `crates/kernel`: the receiver, `kernel8.img`

```sh
cargo test               # protocol tests on the host
scripts/build.sh         # target/kernel8.img (needs the aarch64-unknown-none target and llvm-tools)
scripts/qemu-test.py     # boots the kernel in QEMU (raspi4b), checks log and picture
```

`scripts/sdcard.sh` builds `target/luneo-beam.img` for the SD card (downloads the Raspberry Pi firmware). Log: GPIO
14/15, 115200 8N1, 3.3 V. The green LED blinks once a second while the kernel runs.

License: GPL-3.0-only
