# port performance measurements

- date: 2026-12-01T15:56Z
- Portage: Portage 3.0.83 (python 3.14.10-final-0, default/linux/amd64/23.0/desktop/plasma, gcc-16, glibc-2.43-r4, 7.3.5-p1-gentoo-dist-bin x86_64)
- CPU: AMD Ryzen 5 5500 (12 threads)
- port: port 0.3.2 — Gentoo Portage TUI, not MacPorts (./target/release/port)
- runs per command: 5 (hyperfine, 1 warm-up; warm caches)

Ranked slowest first. Budget: first dashboard frame under 50 ms with a warm cache.

| Rank | Mean (ms) | ± (ms) | What | Command |
| ---: | ---: | ---: | :--- | :--- |
| 1 | 13144.2 | 225.0 | emerge --pretend @world | `emerge --pretend --quiet --update --deep --newuse @world` |
| 2 | 4277.0 | 30.8 | port check | `./target/release/port check` |
| 3 | 3292.9 | 16.9 | glsa-check --list affected | `glsa-check --list affected` |
| 4 | 2034.2 | 5.8 | equery belongs /usr/bin/vim | `equery belongs /usr/bin/vim` |
| 5 | 1353.4 | 5.5 | emerge --pretend sys-apps/portage | `emerge --pretend --quiet sys-apps/portage` |
| 6 | 656.5 | 1.3 | equery depends sys-libs/zlib | `equery --quiet depends sys-libs/zlib` |
| 7 | 205.7 | 1.2 | portageq best_visible | `portageq best_visible / sys-apps/portage` |
| 8 | 182.6 | 1.6 | eselect news count new | `eselect news count new` |
| 9 | 175.0 | 2.0 | portageq envvar (1 var) | `portageq envvar MAKEOPTS` |
| 10 | 173.6 | 1.7 | portageq envvar -v (7 vars, batched) | `portageq envvar -v MAKEOPTS EMERGE_DEFAULT_OPTS FEATURES ACCEPT_KEYWORDS PORTAGE_TMPDIR DISTDIR PKGDIR` |
| 11 | 114.2 | 0.7 | port search vim | `./target/release/port search vim` |
| 12 | 42.9 | 0.3 | qfile /usr/bin/vim | `qfile /usr/bin/vim` |
| 13 | 37.5 | 0.6 | port why sys-libs/zlib (native vdb) | `./target/release/port why sys-libs/zlib` |
| 14 | 35.9 | 0.7 | eix --xml vim | `eix --xml vim` |
| 15 | 29.3 | 0.5 | port world | `./target/release/port world` |
| 16 | 27.4 | 1.0 | qdepends -Q sys-libs/zlib | `qdepends -Q sys-libs/zlib` |
| 17 | 20.4 | 0.5 | port belongs /usr/bin/vim (native vdb) | `./target/release/port belongs /usr/bin/vim` |
| 18 | 0.8 | 0.1 | port --version | `./target/release/port --version` |

First dashboard frame: **1 ms** (`PORT_TIMING=1`, reported by the author; budget 50 ms).

## Findings from the first run (2026-12-01)

| Question | Before | After | Result |
| :--- | ---: | ---: | :--- |
| Which package owns a file | `equery belongs`: 2034 ms | `port belongs` (vdb CONTENTS): 20 ms | ~100× faster; also faster than `qfile` (43 ms) |
| What depends on a package | `equery depends`: 657 ms | `port why` (vdb *DEPEND): 38 ms | ~17× faster |
| Several Portage settings | `portageq envvar` per variable: 175 ms each | one `-v` call for 7 variables: 174 ms | the cost is Python start-up, so batching saves ~175 ms per variable avoided |
| First dashboard frame | — | 1 ms | inside the 50 ms budget |

Problems the run exposed, fixed after it (not yet re-measured):
- `port check` took 4.3 s: it ran `emerge --version` (Python, ~0.4 s), `eselect news` and `glsa-check` (3.3 s)
  one after another. Now the Portage version comes from the vdb, and news and advisories use the
  input-keyed cache in parallel; an unchanged system runs neither.
- `port search` took 114 ms against 36 ms for one `eix`: it ran two eix processes (substring, fuzzy)
  in sequence and scanned the vdb after them. They now run concurrently.

Out of port's hands: `emerge --pretend @world` (13 s) is Portage's dependency calculation; Phase 1.6
(not repeating it for an unchanged state) is the remaining lever.
