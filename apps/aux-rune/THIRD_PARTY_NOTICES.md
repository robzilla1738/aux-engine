# Third-party notices — `apps/aux-rune`

This application workspace links two MIT-licensed trees plus their transitive dependencies. It is
not distributed, so nothing here is a packaging step; it is the obligation record the pin needs.

## Pinned Rune

- Source: <https://github.com/anomalyco/rune> at `37bce000e1c9ca28d52e9135a4959ca07cf39a2c`.
- License: MIT (`LICENSE` at the pin), plus its own bundled-asset and dependency notices in
  `THIRD_PARTY_NOTICES.md` at the same revision. That file must travel with any binary built from
  this workspace.
- One upstream crate carries a second licence: `rune-text-fonts` is `MIT AND OFL-1.1` because it
  embeds the Inter and IBM Plex Mono fonts, which are under the SIL Open Font License 1.1. OFL
  obligations (accompanying licence text, no selling the fonts on their own, reserved font names)
  therefore apply to any binary that keeps `embedded-fonts` — the reduced feature set does keep it.
- Attribution obligation under MIT: reproduce the copyright notice and permission text.

## Aux Engine

- Source: this repository, MIT (`LICENSE` at the repository root). Reached only through the
  `ae-embed` path dependency.

## Root certificate data

- `webpki-root-certs` carries Mozilla's root certificate list as data under the Community Data
  License Agreement, Permissive 2.0. The licence text has to be made available with the data.
  The owner approved it on December 23, 2026.

## Dependency licence gate

`deny.toml` allowlists the licence set actually present and is checked with:

```sh
cargo deny check licenses bans sources advisories
```

Current result: `advisories ok, bans ok, licenses ok, sources ok`.

## How to refresh the upstream notice

```sh
cargo vendor --locked vendor/            # or read the pin's THIRD_PARTY_NOTICES.md directly
```

The pin's file is authoritative and must be copied verbatim before any distribution work, which
this experiment leaves out of scope.
