# Intl CLDR supplement

`crates/ae-js-vm/src/intl/cldr49/data.rs` is generated from the official
Unicode CLDR **49.0.0** release (`release-49` tag of `unicode-org/cldr`) by
`gen_cldr49_intl.py`. It supplies the Intl layer with the CLDR datasets that
ICU4X 2.4's published compiled data does not ship:

- named compound unit patterns (`speed-kilometer-per-hour`, …) for `en`,
  `de`, `ja`, `ko`, and `zh-Hant`;
- English flexible day-period names and the `B` hour rules;
- cardinal plural rules for `gv`, `kw`, `se`, and `sma`;
- English calendar type display names for `Intl.DisplayNames`;
- CLDR `calendarPreferenceData` ordered region lists;
- CLDR `miscPatterns` number range patterns for common locales.

The lookups in `crates/ae-js-vm/src/intl/cldr49/mod.rs` walk the ICU4X locale
fallback chain and only answer for the data locales the tables cover, so
locales outside the generated set keep ICU4X's own behavior.

## Regenerating

From the repository root (requires network access to `raw.githubusercontent.com`
and Python 3.11+):

```sh
python3 tools/intl/gen_cldr49_intl.py
cargo fmt --all
```

Regenerate deliberately and commit the generated module together with any
generator change. The generator reads `SANCTIONED_UNITS` from
`crates/ae-js-vm/src/intl/number.rs`, so the CLDR type → ECMA-402 unit mapping
cannot drift from the engine's sanctioned-unit list.

No network access happens at runtime or at build time: the generated tables are
compiled into the VM like any other source file.
