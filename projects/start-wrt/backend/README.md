# Backend — StartWRT Rust Crates

Rust crates powering the StartWRT router daemon and CLI — members of the root monorepo Cargo workspace. Reads and writes OpenWrt UCI configuration files, manages security profiles, WiFi, Ethernet, VPN, and authentication — all exposed via JSON-RPC 2.0.

## Crates

| Crate            | Package                          | Description                                                                   |
| ---------------- | -------------------------------- | ----------------------------------------------------------------------------- |
| `ctrl`           | `startwrt-core` (lib `startwrt`) | RPC server (Axum) + CLI. Produces a single `startwrt` binary.                 |
| `uciedit`        | `uciedit`                        | Zero-copy UCI config parser/writer with atomic writes and conflict detection. |
| `uciedit_macros` | `uciedit_macros`                 | `#[derive(TypedSection)]` proc macro for compile-time-safe UCI access.        |
| `dnsfwd`         | `startwrt-dnsfwd` (lib `dnsfwd`) | DNS forwarder for one profile. Produces the `startwrt-dnsfwd` binary.         |
| `dnscrypt`       | `dnscrypt`                       | DNSCrypt v2 client, vendored from crates.io 0.3.0; see its `CHANGELOG.md`.    |

Other directories:

- `firstboot_config/` — The image's factory UCI configs. `startwrt-image` supplies them to OpenWrt's `rootfs-overlay` to populate `/etc/config/` during image assembly
- `files/` — Init scripts, the serial console dispatcher and the sysupgrade keep lists, which the `startwrt` and `startwrt-image` packages install (`../package/startwrt/Makefile`)
- `hotplug/` — Interface hotplug scripts (proxy ARP, published ports, port control, remote access), installed in `/etc/hotplug.d/iface/`
- `nftables/` — fw4 includes, laid out as under `/usr/share/nftables.d/`: `table-pre/` inside `table inet fw4`, `ruleset-pre/` outside it, and `chain-pre/<chain>/` at the top of that fw4 chain. The package installs them in `/usr/share/startwrt/nftables.d/`; adoption or `startwrt-image` links them into place
- `config_experiments/` — Reference UCI configs for manual testing
- `notes/` — Research notes

## Quick Start

Run from the repo root and always scope with `-p` — a bare `cargo build`/`cargo test` targets the entire monorepo (see [AGENTS.md](AGENTS.md)):

```bash
make start-wrt                              # Build web + daemon/CLI binary
cargo test -p uciedit                         # Run UCI parser tests
```

Cross-compilation for the router target (riscv64) is handled by `../build/build-rust.sh` (`projects/start-wrt/build/build-rust.sh`).

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md) — Backend internals: transport, modules, UCI library, error types
- [AGENTS.md](AGENTS.md) — Development guide: adding endpoints, typed sections, testing
- [../API_CONTRACT.md](../API_CONTRACT.md) — Complete RPC endpoint contract with Rust types
