# port performance

Measured with `contrib/perf.sh` (hyperfine, 5 runs + 1 warm-up, warm caches) on the author's machine:
AMD Ryzen 5 5500 (12 threads), Portage 3.0.83. Every run is kept in `docs/perf-runs/`.

## Before / after (Phase 1)

| What | Before | After | How |
| :--- | ---: | ---: | :--- |
| Which package owns a file | `equery belongs` 2030 ms | `port belongs` 20 ms | vdb `CONTENTS`, no subprocess (also beats `qfile`, 43 ms) |
| What depends on a package | `equery depends` 656 ms | `port why` 37 ms | vdb `*DEPEND`, no subprocess |
| `port check` | 4277 ms | 3.5 ms | Portage version from the vdb; news and advisories cached by input key, run in parallel |
| `port search vim` | 114 ms | 64 ms | both eix runs and the vdb scan concurrently (one `eix` alone: 36 ms) |
| Several Portage settings | 7 × `portageq envvar`: ~1200 ms | one `-v` call: 171 ms | batching (cost is Python start-up, ~170 ms per call) |
| First dashboard frame | — | 1 ms | budget 50 ms |

`port check` at 3.5 ms is the cached case (nothing changed). After an install or a news item, it runs
`glsa-check` / `eselect news` again (~3.3 s, in parallel), once.

## Not in port's hands

- `emerge --pretend @world`: 13.1 s of Portage dependency calculation. port no longer repeats it for an
  unchanged system (see "pretend cache" in the README).
- `glsa-check`: 3.3 s per run; cached by input key.

## Open measurements

- Read-only queries during a merge (lock errors?): `contrib/stress-readonly.sh`.
- `emerge --regen` for overlays without a metadata cache: `contrib/regen-test.sh`.
- O2 against O3 for port's own code: `contrib/bench-opt.sh`.

## Latest run

<!-- latest-run -->
See `docs/perf-runs/2026-12-01-after-fixes.md`.
<!-- /latest-run -->
