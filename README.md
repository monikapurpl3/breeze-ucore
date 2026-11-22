<div align="center">

# Breeze μCore

**Breeze μCore (read micro-core), small enough for a microcontroller.**

The LAN-first control server for Midea air conditioners, rewritten for chips
with a few hundred kilobytes of RAM — an ESP32-S3 first. Based on
[Breeze Core](https://github.com/monikapurpl3/breeze-core-native)'s API, so the
Breeze app, breezectl and your scripts work with it unchanged; no web panel,
no command line, nothing a microcontroller cannot carry.

[![License](https://img.shields.io/badge/license-AGPL--3.0-blue)](LICENSE)
[![Status](https://img.shields.io/badge/status-in%20development-e69138)](#status)
[![Follows](https://img.shields.io/badge/follows-Breeze%20Core%204.4.0-6aa84f)](DESIGN.md#versions)

</div>

## Why

A Breeze Core server today needs a computer: a Raspberry Pi, a NAS, a router
with room to spare. μCore is for a board that costs a few euros, draws half a
watt and never needs an operating system update — and still does what puts
Breeze Core a step above the vendor's platform:

- **The same API**, route for route, for everything it keeps: units and their
  state, control with `not_applied`, capabilities, pairing with device tokens
  and Ed25519-signed requests, timers, schedules, programs and temperature
  curves, and the live stream.
- **Held to Breeze Core, not just modelled on it.** A differential test runs a
  real Breeze Core and μCore on the same emulated air conditioners
  (breeze-mock) and requires
  the same status, headers and body for every request it compares.
- **Built to port.** The core is `no_std`, does no I/O of its own, runs on one
  thread with every limit fixed at compile time; a new chip is a small adapter,
  not a port.
- **API only**, for people comfortable with an API key, `curl` and
  [breezectl](https://github.com/monikapurpl3/breezectl).

## Status

**In development; nothing released yet.** Every route μCore keeps answers as
Breeze Core 4.4.0's does under the differential test, and Breeze Core's own
`diag` passes against it. It runs on an ESP32-S3 and an ESP32-C6 in
Espressif's QEMU (`diag`: 67 checks with eight emulated units), keeps its files
in flash safe from power cuts, and sets its clock and zone itself: 455 KB of
application on the S3, 827 KB with Wi-Fi. Given an internet name, it can
also be reached from outside: HTTPS with a pinned certificate, and the
router asked for the port (about 50 KB more; [DESIGN.md](DESIGN.md#reachable-from-the-internet)).
A real board is next.

μCore does not come as a ready binary: the **[deployer](deploy/)** (a page in
the browser and a helper on your computer) builds it for your board, fetches
your units' tokens with [breeze-token](https://github.com/monikapurpl3/breeze-token),
and puts it on the board. So μCore itself no longer adds, renames or removes
units: the unit list is the deployer's. For now it builds for the emulated
boards only.
[DESIGN.md](DESIGN.md) has the plan, the milestones and the reasoning.

## Versions

`1.0.0u4.4.0` is μCore 1.0.0 following Breeze Core 4.4.0. On the wire,
`/api/version` says `4.4.0+u1.0.0`, so clients see the API they speak.

## Building

```sh
cargo build --release -p ucore-host     # target/release/ucore
cargo test --workspace
```

The host build is configured as Breeze Core is: `AC_CONFIG_DIR` holds
`config.json` and `devices.json` (Breeze Core's own files), and `BREEZE_HOST`
and `BREEZE_PORT` say where to listen. The differential test needs a Breeze
Core binary and breeze-mock:

```sh
BREEZE_CORE_BIN=/path/to/breeze-core BREEZE_MOCK_BIN=/path/to/breeze-mock \
  cargo test --workspace --release
```

Adding a unit by address probes it, and Breeze Core probes private addresses
only, so that comparison (`tests/add_by_address.rs`) needs breeze-mock's dummy
network: Linux with `CAP_NET_ADMIN`, a container being enough. It is skipped
elsewhere; its header says how to run it.

## Honest limits

No web panel, no command line, no unit scan (units are added by address), no
cloud token fetch: V3 credentials come from wherever you already keep them.
Breeze Core 4 drives V3 units only, and so does μCore. IPv4 only. Over HTTPS,
two connections at once and requests of at most 8 KB. Until it runs on a chip,
it is a small server for computers and nothing more.

## Licence

[AGPL-3.0-or-later](LICENSE), as Breeze Core is.
