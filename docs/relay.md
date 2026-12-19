# Pair computers with a relay

Use a machine you trust on a private IPv4 network. Each desktop connects to it on TCP port `43157`. [Noise IK](https://noiseprotocol.org/noise.html) authenticates and encrypts each connection. The relay holds a readable copy of the Drop feed.

## Build the relay

With the [Rust toolchain](../README.md#build-and-run) installed, run this from the repository root on the server.

```sh
cargo build --locked --release --no-default-features --bin feral-relay
```

The commands below use `feral-relay` for `target/release/feral-relay` and `feral` for the [installed desktop executable](desktop.md#install). Replace `PRIVATE_IPV4` with the server’s private address and `STATE_DIRECTORY` with a dedicated directory outside the repository.

## Enroll devices

1. On the server, run `feral-relay init PRIVATE_IPV4 STATE_DIRECTORY`. This creates the server identity and `relay.pub`.
2. Quit Feral on each desktop. Run `feral --export-device` to create `device.pub` in its [data directory](desktop.md#data-directory).
3. Transfer only the public files over a trusted channel. On the server, combine the contents of the desktops’ `device.pub` files in `STATE_DIRECTORY/devices`, one key per line. Give each desktop a copy of `relay.pub`.
4. Run `feral-relay serve PRIVATE_IPV4 STATE_DIRECTORY` as the owner of the state directory. Restart it whenever the device list changes.
5. On each desktop, run `feral --pair < relay.pub` from the directory containing the server’s public file. Pairing exchanges existing drops. Reopen Feral for background sync.

To check the connection with Feral closed, run `feral --sync-once`. Keep each `identity` file on its original machine with permissions `0600`.

## Run with systemd

The [service unit](../feral-relay.service) uses `/usr/local/bin/feral-relay` and reads `FERAL_ADDRESS` from `/etc/feral-relay.conf`. Follow the initialization comments in the unit before starting it so systemd can manage the state directory with `DynamicUser`.
