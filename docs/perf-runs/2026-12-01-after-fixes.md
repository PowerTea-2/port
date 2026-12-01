# port performance measurements

- date: 2026-12-01T16:19Z
- Portage: Portage 3.0.83 (python 3.14.10-final-0, default/linux/amd64/23.0/desktop/plasma, gcc-16, glibc-2.43-r4, 7.3.5-p1-gentoo-dist-bin x86_64)
- CPU: AMD Ryzen 5 5500 (12 threads)
- port: port 0.3.2 — Gentoo Portage TUI, not MacPorts (./target/release/port)
- runs per command: 5 (hyperfine, 1 warm-up; warm caches)

Ranked slowest first. Budget: first dashboard frame under 50 ms with a warm cache.

| Rank | Mean (ms) | ± (ms) | What | Command |
| ---: | ---: | ---: | :--- | :--- |
| 1 | 13105.8 | 61.9 | emerge --pretend @world | `emerge --pretend --quiet --update --deep --newuse @world` |
| 2 | 3287.4 | 19.0 | glsa-check --list affected | `glsa-check --list affected` |
| 3 | 2029.6 | 6.6 | equery belongs /usr/bin/vim | `equery belongs /usr/bin/vim` |
| 4 | 1357.6 | 6.9 | emerge --pretend sys-apps/portage | `emerge --pretend --quiet sys-apps/portage` |
| 5 | 655.8 | 1.7 | equery depends sys-libs/zlib | `equery --quiet depends sys-libs/zlib` |
| 6 | 206.5 | 0.8 | portageq best_visible | `portageq best_visible / sys-apps/portage` |
| 7 | 182.3 | 0.8 | eselect news count new | `eselect news count new` |
| 8 | 171.8 | 1.6 | portageq envvar (1 var) | `portageq envvar MAKEOPTS` |
| 9 | 170.9 | 0.9 | portageq envvar -v (7 vars, batched) | `portageq envvar -v MAKEOPTS EMERGE_DEFAULT_OPTS FEATURES ACCEPT_KEYWORDS PORTAGE_TMPDIR DISTDIR PKGDIR` |
| 10 | 63.9 | 0.5 | port search vim | `./target/release/port search vim` |
| 11 | 42.7 | 0.3 | qfile /usr/bin/vim | `qfile /usr/bin/vim` |
| 12 | 36.9 | 0.3 | port why sys-libs/zlib (native vdb) | `./target/release/port why sys-libs/zlib` |
| 13 | 36.0 | 0.6 | eix --xml vim | `eix --xml vim` |
| 14 | 29.2 | 0.1 | port world | `./target/release/port world` |
| 15 | 27.2 | 1.0 | qdepends -Q sys-libs/zlib | `qdepends -Q sys-libs/zlib` |
| 16 | 20.3 | 0.4 | port belongs /usr/bin/vim (native vdb) | `./target/release/port belongs /usr/bin/vim` |
| 17 | 3.5 | 0.1 | port check | `./target/release/port check` |
| 18 | 0.7 | 0.0 | port --version | `./target/release/port --version` |

First dashboard frame: (not measured: run  PORT_TIMING=1 ./target/release/port  and press Esc; see 'first frame drawn')
