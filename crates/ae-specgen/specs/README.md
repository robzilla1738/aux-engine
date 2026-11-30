# Pinned spec inputs

`ae-specgen` consumes the four snapshots in this directory as deterministic inputs. They are curated structured extraction subsets, not byte-for-byte copies of complete upstream specifications and not a claim of exhaustive standards coverage. `SOURCES.json` pins the upstream repositories/revisions and snapshot dates from which the extraction schema was derived. Updating any snapshot without updating `SOURCES.json` in the same commit is a provenance error.

This explicit labeling is intentional: generator output must not silently masquerade as a complete verbatim upstream dataset. Broadening coverage requires a reviewed extraction update with upstream revision evidence.
