# luneo-beam

**Bare-metal gigabit ethernet 15 kHz RGB scanout engine.**\
No OS. No scaler. No codec. Just phosphor.

Turns a Raspberry Pi 4 into a network display for [luneo](https://github.com/tangowerk/luneo): CRTs at 15 kHz RGB
over SCART (Pi2SCART) and HDMI displays. Bare metal Rust, no operating system.

Early development: the kernel gets an address by DHCP and shows pictures sent to UDP port 24198. No pairing yet: any
host in the network can send. Frames change in the vsync, and the sender gets a report of every vsync to render on. luneo's compositor
sends to it as to any other screen (`[[beam]]` in luneo.toml).

- `crates/proto`: the wire protocol (`no_std`, no allocation), used by sender and receiver
- `crates/kernel`: the receiver, `kernel8.img`

```sh
cargo test               # protocol tests on the host
scripts/build.sh         # target/kernel8.img (needs the aarch64-unknown-none target and llvm-tools)
scripts/qemu-test.py     # boots the kernel in QEMU (raspi4b), checks log, DHCP and received pictures
cargo run --release --example send -- ADDRESS   # sends a moving test picture, options in the source
cargo run --release --example send -- ADDRESS --mode 240p60-256 --late   # the pixels of a console over SCART, low latency
```

`scripts/load.py` starts a new kernel over the UART on a running receiver and prints its log, no card swap needed.

`scripts/sdcard.sh` builds `target/luneo-beam.img` for the SD card (downloads the Raspberry Pi firmware). `START=576i50`
makes it start with SCART instead of HDMI; later `scripts/ota.sh install ADDRESS --start MODE` changes that. Log: GPIO
14/15, 115200 8N1, 3.3 V. The green LED blinks once a second while the kernel runs.

License: GPL-3.0-only
