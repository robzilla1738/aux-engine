# Measured binary pairs

Debug builds exceed GitHub's 100 MB file limit, so the executable bytes live
outside git and are pinned by SHA-256 here. Every measurement names its pair;
check the digest before trusting a replayed number, because a mismatch is a
different binary and needs its own run.

| Pair | Binary | SHA-256 |
| --- | --- | --- |
| `pre-extraction-bf724ff7aee7` (source `bf724ff7aee7`) | `ae-shell` | `22fe984d8c3dac838b7ce33856356b83a10ca601b3602b2538446cfde18a9fb9` |
| `pre-extraction-bf724ff7aee7` | `ae-renderer` | `4604ef0587065467b994b72d1821bfb60b79d86c8729da381c82471d8defdce4` |
| `cpu-trace-2-bf724ff7aee7-102836` (source `bf724ff7aee7`) | `ae-shell` | `6cff3af5e0b6f7335769ceaada0b163312e46b368b0cd93da572658118f70767` |
| `cpu-trace-2-bf724ff7aee7-102836` | `ae-renderer` | `eb9195d24b1706a76facff4d408225bf17083821752e3498bd4c99490e7d8816` |
| `post-extraction-e976761884b0` (source `e97676188`) | `ae-shell` | `5db214ad245c52a5db2df23c8eed76c3fee79db3d86bf38b6469300da70ff1fa` |
| `post-extraction-e976761884b0` | `ae-renderer` | `61e2d87b5db647cebd06b4b6c50d9fb1affd8ff2e004fcfbe7b37bbc6ff00f2f` |
| `post-extraction2-000551` (source `e97676188` + uncommitted) | `ae-shell` | `ef5c195cea4d813531355b423b12e7ad6ad1a6c8bf7a0588e8de4e7904ee8b7d` |
| `post-extraction2-000551` | `ae-renderer` | `aa6e89ccf3e408e9d3581a850e078589a54a19b11e75a606be198f2b3e929cd2` |

`post-extraction2` is the pair the current verdict is measured on. Rebuild any
pair with `cargo build -p ae-shell -p ae-renderer` at its source revision.
