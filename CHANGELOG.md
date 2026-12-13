# Changelog

## Unreleased

### Added
- port's package index (`/var/cache/port/index.bin`): every package of every repository with its
  versions, slots, keywords, IUSE and installability (keywords, masks, unmasks), built natively from
  the metadata caches in 0.1–0.7 s. `search`, `info`, `updates`, name resolution and the dashboard read
  it instead of eix (milliseconds); `port updates` compares per installed slot. Rebuilt after every sync; `sudo port index`, `port index --status`.
  `[paths] index` (`""` = off), `[paths] edb_dep`.
- Fast mode, opt-in (`--fast`, or "Use fast version?" in the menus):
  - `port sync --fast`: repositories synced in parallel (`emerge --sync --jobs`), eix-update in the
    background; offers once each to switch gentoo to git and to switch off an eix postsync hook.
  - `port sync --to-git` / `--to-rsync`: gentoo from rsync to a shallow, signature-verified clone of
    the official git mirror (the rsync tree is kept aside and restored on failure), and back.
  - `port update --fast`: every installed package is checked; one targeted
    `emerge --update --oneshot` instead of resolving @world. Targets, grouped by reason with their
    repository: newer version; newer overlay version whose keywords only Portage can tell (no metadata
    cache); moved slot; new slot of a @world entry; masked installed version; USE rebuilds as
    `--newuse`/`--changed-use` decide them, computed by Portage's own USE code in parallel workers
    (IUSE-only comparison when Portage's Python modules are unavailable). Then how each repository was
    read and how many installed packages come from it. No dependency cleanup.
    `contrib/compare-update.sh` diffs it against `emerge -pvuDN @world`.
  - Installs and updates: `--dynamic-deps=n` and parallel builds (`--jobs`, `--load-average`).

### Changed
- Fuzzy matching and vdb listing no longer allocate per comparison; resolving names against large
  candidate lists is no longer quadratic.

## 0.5.0 (2026-12-06)

### Security
- Under sudo, a user config's `[paths]` and `[security]` are ignored (paths decide where root writes;
  they belong in `/etc/port/config.toml`). Fixes root appending to a symlink planted in `/var/tmp`.
- State, journal and log files are opened without following symlinks.
- `port edit` works like `sudoedit`: the editor runs as you on a private copy, then port shows the diff
  and writes back after `y`.
- `[security] sudo = "full" | "restricted"` (system config only). Restricted: user configs ignored under
  sudo; `raw-emerge` and `edit` refused under sudo.
- Package arguments validated everywhere; patch paths contained; patches read with your own rights.

### Packaging
- Minimum Rust raised to 1.88: ratatui 0.30, crossterm 0.29, portable-pty 0.9, clap 4.6. This drops the
  unmaintained/unsound `paste`, `serial`, `pin-utils` and old `lru` that `cargo audit` warned about.
- Ebuild renamed to `port-0.5.0.ebuild`; fetches the `v0.5.0` tag from GitHub; `CRATES` regenerated
  (`contrib/update-crates.sh`) and checked by a test; `optfeature` hints for eix, gentoolkit,
  cpuid2cpuflags and emlop.
- The deprecated `ptui` alias is removed (`install.sh` removes an old symlink).

### Added
- `port updates`: installed packages with a newer version from one `eix -u` (~0.2 s; approximate); the
  dashboard shows the count. Menu: "Available updates".
- `port etc`: pending `._cfg*` updates with a diff each; as root then dispatch-conf after a yes.
- `port size [--top N]`: biggest installed packages and the total per repository (vdb only).
- `port security --update`: updates the installed packages the affected advisories name
  (`emerge --ask --update --oneshot`, @world unchanged). Menu: System maintenance.
- `port fetch --schedule`: prints a nightly systemd timer / cron line (sync, then `fetch --world`);
  port writes no units. Menu: "Fetch sources first" → `nightly`.
- `port rollback <pkg>`: lists the other versions of an installed package that PKGDIR's `Packages`
  index holds, then installs the chosen one (`emerge --usepkgonly --oneshot`); prints the
  `package.mask` line that keeps it. Menu: System maintenance.
- Shell completion of package names (bash, zsh, fish): from the repositories and the vdb, no eix;
  `remove`, `rebuild`, `why` and `rollback` complete installed packages only.
- `port news read`: unread news in `less` (no shell escapes), marked read; the menu offers it.
- `--json` for `search`, `info`, `why`, `history`, `verify`, `tune`, `updates`, `orphans`, `size`, `etc`.
- `contrib/measure-search.sh`: read-only timing of one vs two eix processes for search, on your machine.
- `port orphans`: packages nothing needs (not in @world/@system, no dependent), with why; a read-only
  preview of depclean. Menu: System maintenance.
- Sync throttle: `port update` skips a sync younger than `[update] min_sync_hours` (12); `--sync` forces it.
  The menus and `port check` show how long ago the repositories synced.
- `port install --binpkg` and the menu's Install/Update ask for the binary package policy.
- Variant builds (`port variant`): flag wizard per variant, built-in comparison (time, memory, size), keep one.
- User patches (`port patch add/list/remove`).
- `port resume`, `fetch`, `overlay`, `use`, `cpuflags`, `clean --deep`, action journal.

### Changed
- Faster everyday commands (native vdb reads, incremental emerge.log, input-keyed caches, pretend cache).
- Quiet sync and eix refresh: failures summarised in a short list instead of a flood.
- Plain menu loops until you quit; live status for quiet steps.

### Fixed
- `actions.jsonl` rotates at 1 MiB; `config-changes.jsonl` is compacted at 256 KiB (live entries and their
  numbers kept); only the newest `[output] keep_session_logs` (100) session logs are kept.
- Pretend cache: in-place ebuild edits in local repositories (no `sync-type`) change the key; no caching with
  `--getbinpkg`/`--getbinpkgonly`.
- No panicking paths in normal use; exact benchmark timing; declining a prompt exits 4.

## 0.4.0 (2026-12-01)
- Split into `port` (plain command line) and `portui` (full-screen dashboard).
- Smarter autounmask (marked, journaled, revertible blocks), failure diagnosis and retries.

## 0.3.2
- Baseline imported.
