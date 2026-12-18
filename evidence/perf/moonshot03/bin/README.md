# Measured binary pairs

These binaries were committed at first, but three exceed GitHub's 100 MB limit,
so the executable bytes are dropped here and pinned by SHA-256 instead. Debug
builds, `bf724ff7aee7` source.

| Pair | Binary | SHA-256 |
| --- | --- | --- |
| `pre-extraction-bf724ff7aee7` | `ae-shell` | `22fe984d8c3dac838b7ce33856356b83a10ca601b3602b2538446cfde18a9fb9` |
| `pre-extraction-bf724ff7aee7` | `ae-renderer` | `4604ef0587065467b994b72d1821bfb60b79d86c8729da381c82471d8defdce4` |
| `cpu-trace-2-bf724ff7aee7-102836` | `ae-shell` | `6cff3af5e0b6f7335769ceaada0b163312e46b368b0cd93da572658118f70767` |
| `cpu-trace-2-bf724ff7aee7-102836` | `ae-renderer` | `eb9195d24b1706a76facff4d408225bf17083821752e3498bd4c99490e7d8816` |

Rebuild both from `bf724ff7aee7` with `cargo build -p ae-shell -p ae-renderer`
and check the digests before trusting a replayed number; anything that does not
match is a different binary and needs its own run.
