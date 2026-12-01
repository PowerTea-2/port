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

## Answers to the open questions (2026-12-01)

**Do read-only queries take Portage locks during a merge?** (`docs/perf-runs/stress-2026-12-01-1628.md`)
Reinstalling `sys-apps/which` (17 s) while ten kinds of query ran in loops (2 712 runs): `portageq`,
`eix`, `qlist`, `eselect news` and port's native readers (`belongs`, `why`, `search`, `world`) never
failed and never waited. `emerge --pretend` does take Portage's vdb lock and waited for the merge
once. Consequences:
- `[scheduler] read_during_merge = true` stays the default;
- `emerge --pretend` is classed as a *snapshot* query: it waits for any writer in port instead of
  queueing on Portage's lock, and never calculates against a half-synced repository;
- one native read in 262 saw the package missing mid-reinstall; `port why` now says "being merged right
  now" when Portage's `-MERGING-` entry for it exists.

**Does `emerge --regen` help repositories without a metadata cache?** (`regen-2026-12-01-1628.md`)
Three overlays had none (wayland-desktop, steam-overlay, hyproverlay). `--regen --jobs=12` took 8.4 s and
changed nothing measurable: eix-update 3.6 s → 3.6 s, `emerge --pretend @world` 13.1 s → 13.1 s. port
will not offer it.

**O2 or O3?** (`opt-2026-12-01-1629.md`) Identical within noise for every command (e.g. belongs 20.85 vs
20.71 ms, search 63.8 vs 65.0 ms). The default stays opt-level 3, fat LTO, one codegen unit; your
`RUSTFLAGS` are applied unchanged either way.

**Is a resident Python helper (2.7) needed?** No. The remaining slow paths are Portage's own work
(`emerge --pretend`, `glsa-check`), now cached by input; everything port answers itself is under 65 ms.

## Latest run

<!-- latest-run -->
See `docs/perf-runs/2026-12-01-after-fixes.md`.
<!-- /latest-run -->
