# port

A native Rust frontend and workflow orchestrator for Gentoo's **Portage**. It never
replaces Portage's resolver: Portage still resolves, builds, merges and removes. `port`
adds package discovery (via `eix`), sequenced workflows, a compact installation UI and
safe defaults.

## Contents

- [Install](#install): Build and install
- [Everyday use](#everyday-use): Usage, Menus, Already-installed packages, Masks and autounmask, When Portage fails: explanations and retries, Quiet sync and eix refresh, Maintenance commands, History, More commands, Bug reports, Machine-readable output and schema, Notifications and milestones
- [Advanced](#advanced): Choosing flags for rebuild, Rebuild with temporary flags, Rebuild fallback, Verifying a rebuild, Variant builds, Binary packages, port tune (advisory), Safer emerge usage
- [Safety](#safety): Security model under sudo, Elevation from the dashboard, Root requirements, Signals and the terminal, Safety, Non-goals
- [Configuration](#configuration): Configuration
- [Performance](#performance): Performance, Start-up speed, Preflight (read-only startup checks), port check speed
- [Development](#development): Development, Tests that need a terminal, Verification status

## Install

```bash
cargo build --release                                   # port + portui (portable)
cargo build --release --no-default-features             # port only: no TUI libraries at all
RUSTFLAGS="-C target-cpu=native" cargo build --release  # local, non-redistributable
./install.sh                                            # checks for an existing `port` first
PREFIX=$HOME/.local ./install.sh                        # alternative location
```

Two programs, one set of commands:
- **`port`**: the plain command line. It never opens a full-screen interface: bare `port` prints a
  short numbered menu on a terminal and the help otherwise, so it is safe in scripts and cron. Updates
  and installs show Portage's own output.
- **`portui`** (feature `tui`, on by default): the full-screen dashboard. Bare `portui` opens it; the
  actions it runs use the compact install screen, and `portui rebuild` the flag wizard. Every `port`
  subcommand works as `portui <subcommand>` too.

`install.sh` installs both binaries (or only `port` when built without `tui`), their man pages and
bash/zsh/fish completions. It refuses to overwrite an unrelated `port` in PATH, shows its resolved path
and owning package (`qfile`/`equery belongs`) and suggests an alternative prefix.
The overlay ebuild is `packaging/overlay/app-admin/port/port-0.5.0.ebuild` with a `+tui` USE flag. It
fetches the `v0.5.0` tag from GitHub; `contrib/update-crates.sh` refreshes its `CRATES` from `Cargo.lock`
(a test fails when they differ). Optional tools are listed by `optfeature` after install.

Measured (release build, 0.5.0): `port` 4.0 MB + `portui` 4.1 MB; startup (`port --version`) 1.8 ms,
the same as 0.4.0 with its older libraries.

Release profile: `opt-level=3`, fat LTO, 1 codegen unit, stripped, `panic=abort` (a panic ends the
program at once; the panic hook still restores the terminal, and background checks report failures as
"unavailable" instead of panicking).
Minimum Rust: 1.88 (ratatui 0.30; Gentoo stable ships newer).

## Everyday use

### Usage

```bash
port                          # numbered menu (help when not on a terminal)
portui                        # full-screen dashboard
sudo port update              # sync -> eix-update -> @world -> depclean -> preserved-rebuild
sudo port update --sync       # sync even if the repositories synced in the last 12 h
sudo port update --fast       # fast mode: targeted update from port's index (see Performance)
port update --pretend         # no root needed; --no-clean, --with-bdeps
sudo port emerge nvim         # eix-resolved; ambiguity -> numbered selection
sudo port install firefox mpv # one transaction
sudo port remove firefox      # --deselect, then depclean of exactly that atom (--deselect-only)
port search llvm
port updates                  # installed packages with a newer version (port's index: ms; approximate)
port orphans                  # packages nothing needs: a preview of depclean, with why
port size [--top N]           # biggest installed packages, total per repository
port etc                      # pending ._cfg* config updates with a diff each (sudo: then dispatch-conf)
sudo port news read           # unread Gentoo news in a pager, marked read
sudo port rollback vim        # earlier version from a binary package in PKGDIR (no compiling)
port security                 # GLSA advisories that affect this system (glsa-check, read-only)
sudo port security --update   # then update just the affected packages (emerge --update --oneshot, asks)
port info media-libs/mesa [--deps --rdeps --uses --files]
port history [--limit N] [--native]
port check
sudo port clean [--distfiles | --preserved]
sudo port sync [--fast]       # --fast: no eix-update wait; --to-git / --to-rsync switch gentoo
sudo port index [--status]    # rebuild port's package index (also done after every sync)
port raw-emerge --help        # untouched passthrough, inherited terminal
port belongs /usr/bin/vim
port config
```

Global: `--no-tui` (plain output), `--config FILE`. System-changing commands must be run as
`sudo port ...`; `port` never calls sudo itself. Exit codes of Portage are preserved
A failing Portage child keeps its own status; codes `port` itself returns:

| Code | Meaning |
| :--- | :--- |
| 0 | Success |
| 1 | Generic error |
| 2 | Usage error (bad arguments, contradictory flags, invalid config) |
| 3 | Precondition failed (not installed, missing tool, not root, no match) |
| 4 | User cancelled or declined |
| 5 | Partial failure (reserved for queues; not yet returned) |
| 6 | Parse error (`emerge --pretend` output unparseable; raw output shown) |

(Earlier versions used 77 for root-required and 130 for cancel.) `portui` has a name no other tool
uses, so it also helps where another `port` is on `PATH`.

#### Package resolution
Atoms (`cat/pkg`, `=cat/pkg-1.0`, `@set`) go to Portage untouched. Plain names go through
port's index (below; `eix --xml` when the index is missing or out of date), are ranked (exact > prefix > substring > fuzzy)
and auto-selected only when unambiguous: one exact name, or one confident lone match. Everything
else gives a numbered prompt (`1`, `1,2,3`, `r` refine, `q` cancel). No match never guesses.
Without eix, atoms still work and `port` says fuzzy resolution needs `app-portage/eix`.
A stale/missing eix index (a repo synced after the index was built) triggers a warning.
Masks, keywords and USE are only changed through the reviewed autounmask flow below.

#### Compact installation screen
World updates, installs and preserved rebuilds run emerge (with `--ask` kept, and
`--quiet-build=y`) inside a PTY. The screen shows the current package, completed/total
packages, stage (read from Portage's `>>>` markers and the package's `build.log`), elapsed time
and recent output. Progress is derived only from real completion events; there is no
per-package percentage. When Portage asks something, the screen switches to raw output and your
keys go to Portage. Keys: `L` build log, `R` raw output (F2 back), `Q` request cancellation
(Ctrl-C, then SIGTERM, then kill), `H` help. On failure the package, phase and `build.log`
path are shown and the exit code is preserved. Without a TTY, with `--no-tui`, or if the UI
cannot start, a transparent PTY relay is used. Raw session logs are kept in
`~/.local/state/port/sessions/`.

#### Dashboard (`portui`)
Numbered actions; `1,2,3` queues them in order, shows an editable plan (`x` remove,
`K`/`J` reorder), then runs them with the same code as the CLI.

### Menus

Every feature is a `port` subcommand and also reachable from the menus (bare `port`, and `portui`):

| # | Menu | What is behind it |
| ---: | :--- | :--- |
| 1–8 | Update, Install, Remove, Search, Inspect, History, Maintenance, Raw emerge | as before |
| 9 | USE flags of a package | `port use`: show, then optional changes |
| 10 | Variant builds | `port variant`: wizard, build, compare, keep; also pick/bench/drop |
| 11 | Overlays | `port overlay`: list, enable, disable, list available |
| 7 | Maintenance | depclean, preserved rebuild, distfiles (deep), checks, sync, rebuild with flags, resume, fetch first (or nightly), binpkgs (deep), build logs, CPU flags, patches, autounmask entries, news, bug report, doctor, orphans, pending config updates, biggest packages, security advisories, rollback |

### Already-installed packages

`port install` adds `--noreplace` (`[install] noreplace`, default on): a package that is already installed
is added to @world and not rebuilt, and `port` says so. `--reinstall` rebuilds anyway.

### Masks and autounmask

Install and update are reactive: `port` reads the output of the run that already failed, so a
normal install costs no extra dependency calculation.

- emerge runs with `--autounmask=y --autounmask-write=n`: Portage prints what it needs but never
  writes `._cfg` files or asks its own "add these changes?" question, so there is one prompt, from `port`.
- `port` shows the exact lines and files and flags risky ones (`package.mask` unmasks with the
  developers' reason, `**` live/unkeyworded ebuilds, licences to accept), then asks:

  | Key | Mode | What happens |
  | :-- | :--- | :----------- |
  | `y` | persistent (default) | written in a marked block; stays until you revert it |
  | `t` | temporary | written, then removed after this run (see below) |
  | `o` | one-shot | nothing written; the retry runs with `ACCEPT_KEYWORDS="~amd64"` in emerge's environment. Offered only when every change is a `~arch` keyword. It applies to the **whole transaction**, not just the packages listed |
  | `n` | — | nothing changes |

- The run then **resumes at the step that failed** (an update does not sync again).
- Every entry is journaled (`config-changes.jsonl` in the state dir: `/var/lib/port` as root): number,
  file, entry, kind, mode, creation time and the result of the build that needed it. The CLI prints
  `+ #N entry (mode)` and the undo command for each entry created, and `- removed ...` for each one removed.
- Temporary entries are removed after the run. If any version of the package is installed, removing a
  keyword/unmask entry makes the next `@world` update try to downgrade it or report a conflict: port
  says so and asks; declining keeps the entry as persistent.
- Entries already granted anywhere in Portage's config (any file under `package.*/`, unversioned
  `cat/pkg ~amd64` covers `=cat/pkg-1.2 ~amd64`) are not written again.
- `[autounmask] keywords = "package"` writes `cat/pkg ~amd64` instead of `=cat/pkg-1.2 ~amd64`, so the
  next version bump needs no new change (`**` entries always stay versioned).
- `[autounmask] auto_apply = true` (only from `/etc/port/config.toml`) applies routine changes
  (`~arch`, USE, licence) as persistent without asking; masks and `**` are always confirmed.
- Lines outside port's marked blocks are never edited.

```bash
port autounmask list                    # entries with number, mode, date, build result (--json too)
sudo port autounmask revert 3           # by number; also an exact entry line, or category/package
sudo port autounmask revert --all       # every block port added (old: --revert)
sudo port autounmask tidy               # drop entries whose version is gone from the tree and not installed
sudo port autounmask <pkgs>             # check in advance, without installing (persistent only)
```
Reverting a keyword/unmask entry of an installed package shows the same downgrade warning.
Disable with `--no-autounmask` or `behavior.autounmask = false`.

### When Portage fails: explanations and retries

After a failure that autounmask cannot fix, `port` explains Portage's output and names the next step
(`[install] explain_failures`, default on). Unrecognised output gets no guess.

**Resolution failures** (slot conflicts, skipped updates, blockers): port offers numbered retries of the
failed step and prints the exact command for each before anything runs: `--backtrack=100`,
`--complete-graph`, `--verbose-conflicts` (more detail, rarely a fix by itself) and `--exclude=<cat/pkg>`
for each package in the conflict that you did not ask for. Each is offered once per run.

**Failed builds**: port reads the tail of the build log and classifies it: parallel-make race, out of
memory, disk full, compiler flags or LTO, or other. Tier 1 recovery, one keypress each, all reversible:
- retry once with `MAKEOPTS=-j1` in emerge's environment (race, out of memory, other): nothing is written;
- `-O2` without LTO for that package only (flags/LTO): `/etc/portage/env/port-<cat>_<pkg>.conf`
  (appends `-O2 -fno-lto` to C/C++/Fortran flags and `-fno-lto` to LDFLAGS) plus a `package.env` entry in
  a marked block, journaled; `sudo port autounmask revert <N>` removes both;
- free-space and RAM hints from the log.

Unknown failures show the log path and suggest `port doctor --report`, and how to place a fix you have
(Tier 2, below). port never writes a patch itself, never modifies sources and never applies anything
silently.

**Tier 2: a fix you have** (from the bug tracker or upstream):

```bash
sudo port patch add app-editors/vim fix-gcc16.patch   # shows it, asks, places it
sudo port patch add vim fix.patch --this-version      # only for the installed version
port patch list                                       # port's patches and your own files there
sudo port patch remove 7                              # by number, file or category/package
```

`patch add` accepts only a unified diff, shows the files it touches, the line counts and the diff itself,
and only after you confirm writes it to `/etc/portage/patches/<cat>/<pn>[-<version>]/NN-name.patch`, where
Portage applies it at the next build (`eapply_user`, EAPI 6+). Nothing changes until then, and the build
fails if the patch does not apply. Each placed patch is journaled (number, package, file, build result) and
starts with a `# added by port` header; `patch remove` deletes only such files, never your own patches. It
offers to rebuild the package right away.

Other recognised cases: package not found (search, sync, overlay hint), binary-only mode without a
binary, every version masked (EAPI too new → update Portage first; profile masks), REQUIRED_USE (with a
ready `package.use` line), circular dependencies, fetch failures and fetch restriction, checksum mismatches.

### Quick answers: updates and orphans

`port updates` lists installed packages with a newer installable version from port's index (a few ms;
one `eix -u` when the index is not current) instead of a 13 s `emerge --pretend`. It compares versions only, so USE changes and rebuilds are not in it;
`port update --pretend` stays the exact plan. The dashboard shows the count ("Updates: 5 available").

`port orphans` lists installed packages that are not in @world or @system (read from the profile) and that
no installed package depends on, plus packages only those need. It reads the vdb directly and errs on the
side of keeping (every `||` alternative counts as needed). It is a preview: `sudo port clean` runs
`emerge --depclean`, which decides and asks first. Both take `--json`.

### Quiet sync and eix refresh

`port update` skips the sync (and the eix refresh) when every repository that syncs was synced less than
`[update] min_sync_hours` ago (default 12; Gentoo asks rsync users not to sync more than about once a day)
and says so; `port update --sync` or `port sync` syncs anyway, `min_sync_hours = 0` always syncs. The age
comes from emerge.log (`=== Sync completed for <repo>`), and the menus and `port check` show it
("Repositories synced 3 h ago").

During `port update` and `port sync`, the output of the sync (including postsync hooks such as eix's,
which run `eix-update`) and of `eix-update` goes to the session log only. Afterwards port prints the
repositories synced (and any that failed), the eix database size and, if eix could not read some
ebuilds, every affected package grouped by repository and reason, versions folded:

    synced: gentoo, wayland-desktop, steam-overlay, hyproverlay, guru
    eix index refreshed: Database contains 21997 packages in 189 categories
    eix could not read 33 ebuild(s); they are broken in their repository (not caused by your system or port):
      wayland-desktop: 33 ebuild(s)
        cmake: EAPI 7 not supported
          gui-desq/desq-session (0_p20210228, 9999)
          ...
        No supported implementation in PYTHON_COMPAT.
          gui-wm/newm (0.3a, 9999)
      These packages cannot be installed from there as they are. If you do not use that repository:
        sudo eselect repository disable wayland-desktop

When a postsync hook already runs eix-update, the separate "Refresh eix index" step is skipped (it would
repeat the same work). This happens with overlays that ship no metadata cache: eix sources every ebuild,
and ebuilds written for older eclasses or Python versions fail. A failed sync also shows its last 20
lines. With `--no-tui` the raw output is shown as before.

### Maintenance commands

Every one of these previews with `--dry-run`, and records what it did in the action journal
(`actions.jsonl` in the state dir), which `port history` shows after Portage's own history.

| Command | What it does |
| :--- | :--- |
| `port resume [--list] [--skipfirst]` | Shows what an interrupted emerge left (Portage's resume list in `mtimedb`) and the package it stopped at (from `emerge.log`), then offers, with the exact command: 1 try again (`emerge --resume`), 2 skip that package (`--resume --skipfirst`). `--list` needs no root; `--json` |
| `port fetch <pkgs> \| --world [--build]` | Downloads everything first (`emerge --fetchonly`). With `--build` it then builds with downloads disabled (`FETCHCOMMAND=/bin/false`), so a long build never stalls on the network halfway |
| `port fetch --schedule` | Prints a nightly systemd timer and a cron line: sync, then `fetch --world`. port writes nothing; you copy it. The morning `sudo port update` then skips the fresh sync and builds from downloaded sources |
| `port overlay list [--available [word]]` | Configured repositories (read from repos.conf) with how many installed packages came from each; `--available` lists what `eselect repository` can enable. `--json` |
| `port overlay enable <name>...` | `eselect repository enable`, then syncs just that repository (`emaint sync -r`) and refreshes eix, with the quiet summaries |
| `port overlay disable [--remove] <name>...` | Lists installed packages from it and asks first; `--remove` also deletes its files |
| `port use <pkg>` | The package's USE flags: on/off in the installed build (or the ebuild default), what your package.use sets, and the description (metadata.xml, use.desc). `--json` |
| `port use <pkg> +flag -flag` | Writes the change to a marked, journaled `package.use` block (undo: `port autounmask revert`), warns when another package.use line sets the opposite, refuses unknown flags (unless `--force`), then offers to rebuild the package |
| `port cpuflags` | Runs `cpuid2cpuflags`, compares with your current `CPU_FLAGS_*` and prints the line to add. Never edits a file. `--json` |
| `port clean --distfiles \| --binpkgs [--deep]` | `eclean-dist` / `eclean-pkg`: preview, confirmation, then the clean; `--deep` keeps only files of installed versions |
| `port doctor --report` | Paste-ready bug report (see below) |

Resolution retries (`--backtrack`, `--complete-graph`, `--verbose-conflicts`, `--exclude`) are offered after a
failed install or update; see "When Portage fails".

### History

`port` keeps its own metadata (flags, mode, resolved atom, exit status, log path) in an append-only
JSONL file: `/var/lib/port/history.jsonl` as root, `$XDG_STATE_HOME/port/history.jsonl` otherwise.
One record per line, one `write_all` per record; unreadable or truncated lines are skipped with a
warning. At `[history] max_bytes` (default 4 MiB) the file rotates to `history.jsonl.1`; one rotated
generation is kept, so the oldest records eventually age out. Readers and rotation coordinate through
`flock` on `history.jsonl.lock`. Portage's own data stays in `emerge.log`; `port history` reads it
rather than copying it. The older `rebuilds.toml` is still read, never written.

### More commands

`port stats` (totals from emerge.log), `port doctor` (environment check), `sudo port edit <file>` (edits
`/etc/portage/*` like sudoedit: your editor as you, then a diff and a y/N before root writes it; one edit at
a time via `/run/port/edit.lock`; `._cfg*` files are redirected to dispatch-conf),
`port config check [FILE]` (offline validation), `port tip`,
`port moo`, `port completions <shell>` (subcommands, options and package names: `sudo port install fi<Tab>`
reads the repositories, `remove`/`rebuild`/`why`/`rollback` only installed ones), `port man`, global `--json` (search, info, why, history, updates, orphans, size, etc, verify, tune, check, doctor, ...) and global `--dry-run` (previews, changes nothing,
exit 0). In the dashboard `?` shows the keys; the mouse is optional (`[interface] mouse`), and Larry the
Cow (`[interface] larry`) only states facts from checks that succeeded. The ebuild in
`packaging/overlay/` is a template for a personal overlay or GURU (set `SRC_URI`).

### Bug reports

`port doctor --report [--log FILE]` prints a paste-ready report: port, kernel, Portage, eix, gcc/clang,
rustc and ld versions, `emerge --info`, and the last 100 lines of a build log (default: the newest
`build.log` under `PORTAGE_TMPDIR`). The host name, your user name and home directory are replaced;
check the text before posting it. Read-only; `--json` wraps the text.

### Machine-readable output and schema

`--json` works for `check`, `doctor` (and `doctor --report`), `world`, `stats`, `news`, `clean --report`,
`autounmask list`, `search`, `why`, `history` (always from emerge.log), `updates`, `orphans`, `size`, `etc`
and `belongs`. For a status bar: `port --json updates | jq .count`. `port config schema`
prints a JSON Schema generated from `contrib/config.example.toml` (a copy is in `contrib/config.schema.json`).

### Notifications and milestones

`[interface] notify = true` sends a `notify-send` message after a run of 10 minutes or more. Under sudo it
runs `notify-send` as `$SUDO_UID` (child process only; never root, never nested sudo). A milestone line is
printed when the count of packages merged through `port` (completed merges seen in `emerge.log` during runs
`port` started) reaches a multiple of 100.

## Advanced

### Choosing flags for `rebuild`

- Guided: `sudo port rebuild <pkg>` asks optimization level, CPU tuning, LTO, then an "extra flags" step
  (Tab inserts an example). Your choices are APPENDED to the flags the build uses now.
- Direct: `--append-cflags='-g'` adds, `--cflags='-O2 -pipe'` replaces. Same for `--cxxflags`, `--ldflags`,
  `--fflags`, `--fcflags` and `--rustflags`. Quote the value.
- When the same flag appears twice, the last one wins (`-O2 ... -Ofast` means `-Ofast`; `-march=znver3 ...
  -march=native` means native). The preview says so, and warns about `-Ofast`/`-ffast-math` and `-march=native`.
- Rust packages (alacritty, ripgrep, ...) and Go packages do not use CFLAGS for their own code. The preview says
  so when a package inherits `cargo` or `go-module`. For Rust use `--append-rustflags='-C target-cpu=native'`.
  Portage does not record RUSTFLAGS, so `port verify` can show it was requested but not confirm it.
- `port debug vdb <pkg>` shows what Portage recorded (CFLAGS, CXXFLAGS, LDFLAGS) for the installed build.

### Rebuild with temporary flags

```bash
sudo port rebuild media-libs/mesa                       # interactive chooser (TUI)
sudo port rebuild media-libs/mesa --cflags "-O3 -march=native -pipe"
sudo port rebuild media-libs/mesa --append-cflags "-flto" --append-ldflags "-flto"
sudo port rebuild sys-devel/gcc --cflags "-O3 -march=native -pipe" --cxxflags "-O3 -march=native -pipe" --ldflags "-Wl,-O1"
```
Options: `--cflags --cxxflags --ldflags --fflags --fcflags` replace; `--append-*` append to the effective value
(read with `portageq envvar`; an unavailable value is an error, never an append to nothing). Supplying both for one
variable, repeating one, or an unknown option is rejected. With no flags, the chooser asks: optimization
(-O2/-O3/-Ofast/-Os), CPU (`-march=native`, or `-mcpu=native` where the compiler needs it, offered only when a probe of
your compiler accepts it), LTO (full: `-flto=auto` on GCC, `-flto` on Clang; ThinLTO only when the compiler is Clang),
and optional extra flags. Choices are appended to your current flags. Also reachable from the dashboard: Maintenance → 6.

Behavior: the target must be installed; several versions/slots give a numbered choice (never an arbitrary pick). It runs
`emerge --ask --verbose --oneshot --reinstall-atoms cat/pn:slot ATOM`
with `ATOM = =cat/pn-ver:slot::repo` (exact installed instance; Portage only accepts `cat/pn[:slot]` in `--reinstall-atoms`), through the same runner and compact screen as installs.
`portageq best_visible` first checks that this exact version still has a visible ebuild; if not, port stops and explains rather
than upgrading. No unmerge, no `--deep`/`--emptytree`, world file untouched (`--oneshot`). Overrides exist only in the emerge
child's environment; no config file is touched. The preview shows actual effective values and states that overrides apply to
**every package compiled in that transaction**, and that `package.env` entries may still take precedence.
Masks hit during the rebuild go through the same reviewed, reversible autounmask prompt.
`port history` now also lists these rebuilds from `~/.local/state/port/rebuilds.toml` (flags with replace/append, exact atom,
start/end, exit, log path). A rebuild is journaled "started" before Portage runs and finalized only after it exits;
an interrupted one shows as INTERRUPTED.

Source-only guarantee: port adds no `--usepkg=n`-style flags (Portage treats `--usepkgonly=n` as present, which makes
resolution fail with "no ebuilds to satisfy"). A plain emerge builds from source; only `EMERGE_DEFAULT_OPTS` can enable
binaries, so port reads it with `portageq` and, if it contains `--usepkg/--getbinpkg/-k/-g`-style options, runs with
`--ignore-default-opts` plus your remaining default options.

### Rebuild fallback

`rebuild` first asks Portage (`emerge --pretend`) with explicit `--usepkg=n --usepkgonly=n --getbinpkg=n
--getbinpkgonly=n --buildpkg=n`. If a setup rejects that form ("no ebuilds to satisfy"), it retries the same
version without those flags (binaries are kept out through `--ignore-default-opts` and
`FEATURES=-buildpkg`), says which variant worked, and uses that variant for the real run. If every form is
rejected, the error lists each command tried and the next manual check.

### Verifying a rebuild

`port verify <package>` (read-only, no root) compares the rebuild journal with Portage's own install record in
`/var/db/pkg/<cat>/<pf>/`: Portage reported success; the same version is still the only one installed (not upgraded);
`BUILD_TIME` is later than the rebuild's start; and the recorded `CFLAGS/CXXFLAGS/LDFLAGS/FFLAGS/FCFLAGS` equal what port
passed. Exit code 0 only when every check passes. Portage records the flags it was *given*; ebuilds can still filter some
at compile time, so for the compiler lines themselves read the build log.
Manual equivalent:
```bash
d=/var/db/pkg/x11-terms/alacritty-0.16.1
date -u -d @"$(cat $d/BUILD_TIME)"; cat $d/CFLAGS $d/CXXFLAGS $d/LDFLAGS
```

The rebuild journal lives in `/var/lib/port/rebuilds.toml` (override: `[paths] state_dir`), so `sudo port rebuild` and a plain
`port verify` / `port history` see the same data. Older entries kept in `~/.local/state/port/` (root's home when run through
sudo) are still read: use `sudo port verify <pkg>` to see them. Without any journal record, `verify` prints the package's
install record (build time and recorded flags) instead.

### Variant builds

Build the installed version of a package twice with different flags, compare the two, and keep the better
one. Portage cannot hold two installs of one version and slot, so the variants live as binary packages in
separate PKGDIRs under `/var/cache/port/variants/<cat>/<pn>/<name>/` (`[paths] variants_dir`).

```bash
sudo port variant vim            # choose each variant's flags step by step, build, compare, keep one
sudo port variant vim --a '-O3 -march=native' --b '-Os' --b-use '-X'   # the same with flags given
port variant list                # built variants: flags, size, * = installed
sudo port variant bench vim      # compare again (--bench-cmd 'vim -es -c q', --runs N)
sudo port variant pick vim a     # install one (again with the other name to swap)
sudo port variant drop vim       # delete the variants that are not installed
```

**Choosing flags.** Without `--a`/`--b`, port asks for each variant what `port rebuild` asks:
optimization level, CPU tuning, link-time optimization and extra flags (with examples), then USE changes.
`portui` shows the same steps in its full-screen wizard. Choices are appended to the package's effective
flags; nothing under /etc/portage changes.

**Building.** Before starting, port shows both variants, the time from your own build history and the disk
needed, and asks. Builds run `emerge --buildpkgonly --oneshot --nodeps --usepkg=n --getbinpkg=n
=cat/pkg-ver` with the variant's `PKGDIR`; dependencies must already be installed.

**Comparing.** Each binary package is unpacked to a temporary directory and its main program (the one named
like the package, else the first in `usr/bin`) is run there with `--version`: one warm-up, then 20 runs (3
for programs slower than 0.5 s), stdin closed, 10 s limit per run, and never as root (under sudo it runs as
you). Its own libraries are found through `LD_LIBRARY_PATH`. port measures with `wait4` itself (no extra
tool):

                                 a               b
      binary package        50.0 KiB        40.0 KiB ◀
      installed size       142.0 KiB       118.0 KiB ◀
      startup (median)       0.61 ms ◀       0.74 ms
      CPU time (mean)        0.48 ms ◀       0.59 ms
      peak RAM               3.2 MiB         3.2 MiB
      In short: a faster startup (18% less), a less CPU time (19% less), b smaller (17% less).

◀ marks a clear winner (2% or more). `--bench-cmd` times something else; its first word must be one of the
package's own programs. Libraries have no program of their own: give `--bench-cmd` with a program of the
package, or compare sizes only. `--version` measures start-up; for real work give a command that does it.

**Keeping one.** Then port asks which to keep: that variant is installed (`emerge --oneshot --nodeps
--usepkgonly --buildpkg=n` from its PKGDIR) and the other is deleted. `both` or Enter keeps everything for
later (`pick`, `drop`). Every step is in the action journal (`port history`).

### Binary packages

Portage does all binary work; `port` only adds its native flags.

| mode | flag | falls back to compiling |
|---|---|---|
| `inherit` (default) | none | per your Portage config |
| `local` | `--usepkg` | yes |
| `remote` | `--getbinpkg` | yes |
| `local-only` | `--usepkgonly` | no |
| `remote-only` | `--getbinpkgonly` | no |

```bash
sudo port emerge --binpkg local nvim
sudo port emerge --binpkg remote nvim
sudo port emerge --binpkg-only remote nvim     # same as --binpkg remote-only
sudo port update --binpkg remote
port binpkg status                              # read-only
```
Config (optional; flags override it): `[binpkg]` `mode = "inherit"`. Contradictory flags are rejected;
`raw-emerge` is never modified; `make.conf` / `binrepos.conf` are never touched and no binhost is assumed.
The selected policy is shown before and during the operation (dashboard: `B` cycles it). The progress
screen labels a package "binary" only when Portage itself printed `Emerging binary`. `binpkg status` asks
`portageq envvar` for PKGDIR / BINPKG_FORMAT / PORTAGE_BINHOST / FEATURES / EMERGE_DEFAULT_OPTS, reads
`/etc/portage/binrepos.conf` (simple INI), and redacts user info and secret-looking query values.
Autounmask is reactive: it reads the output of an install that already failed, so no extra
`--pretend` runs happen (`port autounmask <pkg>` is the only explicit probe).

### `port tune` (advisory)

Opt-in with `[tuning] collect = true`. While an emerge that `port` launched is merging, a sampler thread
reads `/proc/loadavg`, `/proc/meminfo` and `/proc/pressure/*` (1 s for the first 60 s, then 3 s), keeps
only minima/peaks, and stops when emerge exits; one record per run goes to `tuning.jsonl` in the state
dir (nothing is written when collection is off). `port tune [--profile fast|balanced|quiet]` prints
estimates with run count and confidence, withholds numbers below 5 runs, and never edits `make.conf` or
any other file. Missing PSI or `/proc` files are reported as notes. Heuristics: memory pressure lowers
jobs (RAM-per-job 1.0/1.5/2.0 GiB for fast/balanced/quiet, capped by cores); consistently idle CPU with no
memory/IO pressure raises jobs by at most 25%. Package durations come from `emerge.log` only (no `emlop`
integration). Measured sampler cost: about 22 µs per sample in a debug build (one sample per second).

### Safer emerge usage

- `port raw-emerge ...` looks at the arguments first. Mutating commands without `--ask`/`--pretend` get
  `--ask` added (`[behavior] auto_ask = false` turns that off). `--unmerge` of critical packages (glibc,
  portage, gcc, python, bash, ...) or of `@world`/`@system`, and `--nodeps`, need a typed `yes`. Bare
  `--depclean`, `--emptytree @world` and `--autounmask-write` produce a warning or note. Your arguments are
  never dropped or reordered.
- `[update]` adds `changed_use` (`--changed-use` instead of `--newuse`: fewer rebuilds), `keep_going`
  (`--keep-going`) and `backtrack` (`--backtrack=N`). Defaults are unchanged.
- `rebuild` warns when `PORTAGE_TMPDIR` has under 5 GiB free and prints a time estimate from your own
  `emerge.log` (median of earlier builds of that package; packages without history are listed, never guessed).

## Safety

### Security model under `sudo`

- Root resolves `emerge`, `eix`, `portageq`, `equery`, ... only from `/usr/sbin:/usr/bin:/sbin:/bin`
  (never `$PATH`), and children of a root `port` get that fixed `PATH`. There is no binary-override
  variable; fake-tool shims exist only with the `test-shims` cargo feature (tests).
- Config: `/etc/port/config.toml` (root-owned, trusted) is overlaid by the invoking user's
  `~/.config/port/config.toml` (found via passwd for `$SUDO_USER`, or `--config`), which is untrusted:
  declarative keys only, and its `[paths]` and `[security]` are ignored (paths decide where root writes,
  so they belong in `/etc/port/config.toml`; port prints a one-line note). `$PORT_CONFIG` and
  `$XDG_CONFIG_HOME` are ignored for root. State and log files are opened without following symlinks.
- `port edit` works like `sudoedit`: your editor runs as you on a private copy in `/tmp`, never as root;
  port shows the diff and writes the file back only after you answer `y` (No keeps your copy and says where).
- Who does sudo trust? `[security] sudo` in `/etc/port/config.toml`:
  `"full"` (default) trusts every sudo user completely: `raw-emerge` passes anything to emerge (e.g.
  `--config-root`), which is the same as root. `"restricted"` is for a sudoers rule limited to `port`:
  under sudo, user configs are ignored and `raw-emerge` and `edit` are refused (a real root login still
  has both).
- Root state: journal in `/var/lib/port/`, session logs in `/var/log/port/` (separate from
  `emerge.log`; the newest `[output] keep_session_logs` are kept, 100 by default); journals rotate; nothing is written into the invoking user's home. Non-root: `$XDG_STATE_HOME/port/`.
- No `setuid`, no nested `sudo` from a root process, and no custom Portage lock check (`emerge` reports its
  own lock failure). The only place `port` names `sudo`/`doas` is dashboard elevation (below).

### Elevation from the dashboard

Start `portui` (or bare `port` for the plain menu) as your normal user. Queue actions as usual; actions that change the system are marked `[sudo]` on
the plan screen. Press Enter and `port` re-runs the queue through `sudo` on the same terminal: sudo asks for
your password itself (`port` never sees, stores or forwards it), the actions run as root, and you are back
in the dashboard afterwards. sudo's own timestamp means you are asked once every few minutes, not per action.
Rules: the elevation tool is found only in `/usr/sbin:/usr/bin:/sbin:/bin`; root is asked to run only a
binary that is root-owned and not writable by others (so run the installed `/usr/local/bin/portui` or `/usr/local/bin/port`, not a copy in
your home directory); a root process never elevates. `[behavior] elevation = "sudo" | "doas" | "none"`.
Read-only actions (search, inspect, history) never ask. Not covered by automated tests: the real sudo prompt
(tests use a fake `sudo`).

### Root requirements

| Command | Needs root |
| :--- | :--- |
| `update` (without `--pretend`), `emerge`/`install`, `remove`, `clean`, `sync`, `autounmask`, `rebuild`, `resume`, `fetch`, `rollback`, `security --update`, `overlay enable/disable`, `use` with changes, `patch add/remove`, `variant` (build/pick/drop), `edit`, `etc` (merging), `news read` | yes: `sudo port rebuild nvim` |
| `search`, `updates`, `orphans`, `info`, `history`, `check`, `verify`, `world`, `why`, `news`, `debug vdb`, `binpkg status`, `config`, `autounmask list`, `doctor --report`, `resume --list`, `overlay list`, `use <pkg>`, `cpuflags`, `patch list`, `variant list` | no |

Commands that need root fail before spawning `emerge`, with the exact `sudo port ...` line to run.

### Signals and the terminal

SIGTERM/SIGHUP to `port` are forwarded to emerge's process group and `port` keeps waiting for emerge
(it never abandons or SIGKILLs a running emerge); then terminal state is restored by normal return.
SIGWINCH resizes the PTY so Portage output reflows. Ctrl-Z is ignored (and not forwarded): emerge runs
in its own session with nothing to resume it. Ctrl-C reaches emerge through the PTY. If `port` itself
crashes, the PTY closes and Portage receives SIGHUP; port cannot detach a running emerge.

### Safety rules

No shell execution (argument vectors only); no concurrent emerge; depclean is previewed, confirmed
by `port`, then confirmed again by Portage `--ask`; a failed world update stops the workflow and
cleanup is skipped; declined steps are reported as incomplete; distfiles are never cleaned by `update`.

### Non-goals

`port` will never: edit `make.conf`, or edit anything in `/etc/portage/` outside its own marked,
journaled, revertible blocks (autounmask entries and, as an approved change, failed-build recovery
`package.env` entries with their `env/port-*.conf` files; both only after you confirm, except routine
autounmask changes with `auto_apply` set by root; one-shot USE/rebuild/`-j1`/`ACCEPT_KEYWORDS` overrides
live in the emerge child's environment); talk to the network itself (no curl/git/update checks: all network
activity goes through `emerge`, `eix`, `emlop`, `glsa-check`, `eselect`); implement its own dependency
resolver, resident daemon, binhost server, config merger or package database.

## Configuration

`contrib/config.example.toml` lists every key, its default, and whether it is allowed in a user copy
under `sudo`.
`~/.config/port/config.toml` (or `$XDG_CONFIG_HOME`, `--config`, `$PORT_CONFIG`). Unknown keys
and invalid values are rejected. Defaults:

```toml
[ui]
theme = "catppuccin-mocha"      # catppuccin-latte, mono
animations = true
show_package_details = true
show_recent_output = true
compact_install = true
[update]
sync = true
eix_update = true
deep = true
newuse = true
with_bdeps = false
depclean = true
preserved_rebuild = true
[resolver]
use_eix = true
fuzzy_matching = true
fuzzy_distance = 2              # 0-5
auto_select_exact = true
[output]
quiet_build = true
save_session_logs = true
keep_session_logs = 100         # newest N session logs kept; 0 keeps all
timestamps = true
[behavior]
stop_on_failure = true
confirm_removals = true
[paths]                         # optional overrides
vdb = "/var/db/pkg"
eix_cache = "/var/cache/eix/portage.eix"
repos_dir = "/var/db/repos"
portage_tmpdir = "/var/tmp/portage"
emerge_log = "/var/log/emerge.log"
index = "/var/cache/port/index.bin"   # port's package index; "" = off (eix)
edb_dep = "/var/cache/edb/dep"
```
Under `sudo`, HOME may be your user's or root's; use `--config` or `PORT_CONFIG` if unsure.

## Performance

### port's package index

`/var/cache/port/index.bin` holds every package of every repository (versions, slots, keywords, IUSE,
description) plus whether each version is installable here: keywords against `ACCEPT_KEYWORDS` and
`package.accept_keywords`, `package.mask` from the profiles, the repositories and `/etc/portage`, minus
`package.unmask`. It is read from the metadata caches Portage already keeps (`metadata/md5-cache`, else
`/var/cache/edb/dep` while its `_mtime_` matches the ebuild, else the ebuild's own assignments: live
`if`/`else` branches, quoted and multi-line values, `${PV}` and `$(ver_cut)`), on all CPUs: about
0.1–0.7 s for the whole tree. Each version records which of the three it came from.
`port search`, `info`, `updates`, `install` name resolution and the dashboard's update count read it
directly (no eix, no Python): milliseconds instead of 50–250 ms.

It is rebuilt by root after every `port sync`/`port update`, or with `sudo port index`; `port index
--status` shows its state. Before each use port checks it is current (repository caches and mask/keyword
files by modification time, `make.conf` and the profile): a changed mask or keyword file is applied in
memory; changed repositories make root rebuild it and make a user fall back to eix. Licences
(`ACCEPT_LICENSE`) are not evaluated. `[paths] index = ""` turns it off.

### Fast mode (`--fast`)

Opt-in, for when speed matters more than port's usual thoroughness. The menus ask "Use fast version?"
for update, install and sync.

- **`port sync --fast`** runs `emerge --sync --jobs=<repositories>`: Portage's own scheduler syncs the
  repositories in parallel (masters first, postsync hooks once at the end; a Portage without it ignores
  `--jobs`). It does not wait for `eix-update` (background, low priority; port reads its own index
  meanwhile) and refreshes port's index. It offers, once each (a "no" is remembered in
  `fast-declined` in the state dir): switching gentoo from rsync to git (rsync compares and verifies the
  whole tree: about 45 s of a 50 s sync on a typical machine), and switching off an eix postsync hook,
  which makes every sync wait for eix-update (it removes the hook's execute bit; undo with `chmod +x`).
  Measured: 48–51 s → 9.8 s with git, before the hook and parallel changes.
- **`sudo port sync --to-git`** writes `/etc/portage/repos.conf/zz-port-gentoo-git.conf` (`sync-type =
  git`, the official `gentoo-mirror` repository, depth 1, signed commits verified when
  `sec-keys/openpgp-keys-gentoo-release` is installed), moves the rsync tree aside, clones once and puts
  everything back if the clone fails. Later syncs fetch only new commits (seconds). It refuses when
  `DISTDIR`/`PKGDIR` live inside the tree or `repos.conf` is a single file. `sudo port sync --to-rsync`
  undoes it.
- **`sudo port update --fast`**: fast sync, then every installed package is checked and one
  `emerge --update --oneshot [--newuse] <those packages>` runs instead of resolving all of @world
  (15 s → about 3 s of dependency calculation on a 1200-package system; nothing to update means no
  emerge at all). A package becomes a target, and the list says why and from which repository, for:
  - *newer version*: a newer installable version in its slot;
  - *newer version, keywords checked by Portage*: a newer version in an overlay without a metadata
    cache whose cached entry is missing or outdated. port read it from the ebuild's text (keywords from
    an eclass or a variable cannot be known that way), so it hands it to Portage, which decides;
  - *moved to another slot*: nothing installable is left in the installed slot;
  - *new slot of a @world package*: a plain @world entry whose newest version is in a slot not installed;
  - *installed version is masked*: Portage replaces it with the best visible one;
  - *USE flags changed*: what `--newuse` (or `--changed-use`) would rebuild. Portage itself compares
    the flags each installed package was built with against its current USE (profile, `make.conf`,
    `package.use`, forced, masked and stable-masked flags) and IUSE, with the same package objects and
    rule emerge's resolver uses, in one Python process split over a few workers (about a second).
    Without Portage's Python modules port compares IUSE only and says so.
    `contrib/usecheck-playground.py` checks this against emerge itself on a throwaway Portage system.

  Portage still decides: a target it would not merge (a conflict, a dependency holding an older
  version back) is simply not merged.

  Then one line per repository: how its versions were read (metadata cache, Portage's cache in
  `/var/cache/edb/dep`, or the ebuild) and how many installed packages come from it; installed packages
  from a repository that is no longer configured are listed and left alone. Not covered: dependency
  cleanup. port says how long ago the last full `port update` was and suggests one after 7 days.
  `sudo contrib/compare-update.sh` runs `emerge -pvuDN @world` and `port update --fast --pretend` and
  lists what one would merge and the other would not.
- **Installs and updates in fast mode** add `--dynamic-deps=n` (installed packages' dependencies as
  recorded when they were built) and parallel builds: `--jobs` (a quarter of the CPUs, at most one per
  8 GiB of RAM, 1–4) with `--load-average` = CPUs.

### Native reads, caches and the scheduler

- **Native reads, no subprocess.** `port belongs` reads the vdb's `CONTENTS` files; `port why` and
  `port info --rdeps/--deps/--uses/--files` read the recorded `*DEPEND`, `USE`/`IUSE` and `CONTENTS` of
  installed packages. `equery` is used only for packages that are not installed.
- **emerge.log is read incrementally.** Build-time estimates keep a small index
  (`emerge-log-durations.json` in the state dir) and parse only what was appended since; a rotated log is
  read again. Milestones and `port tune` read only the bytes their own run appended.
- **Batched queries.** Several `portageq envvar` values are read in one `-v` call.
- **One scheduler for concurrency.** Every command port runs is classed as read-only (queries),
  snapshot (`emerge --pretend`: read-only, but waits for any writer, as Portage would make it wait for its
  vdb lock), repository-writing (sync, eix-update, `--regen`) or vdb-writing (merge, unmerge, depclean).
  Queries run in parallel; repository writes run one at a time in order (eix-update after the sync, never alongside it);
  writers never overlap. Preflight, `port check`, `port search` and workflow steps all go through it.
  `[scheduler] read_during_merge = false` also keeps queries out of a running merge.
- **No repeated `emerge --pretend`.** `port update --pretend` and `port install --pretend` store their
  result under a key of everything Portage's answer depends on (arguments, relevant environment variables,
  world file, installed packages, every repository's sync state, all of `/etc/portage`, the binary package
  index). Asked again with nothing changed, port prints the saved result instantly and says so; any change
  recalculates. The newest 8 results are kept in `pretend-cache/` in the state dir.
- **Measuring.** `PORT_TIMING=1` prints start-up marks and, for every external command, its wall time.
  `contrib/perf.sh` (hyperfine) times the external tools against port's native replacements and writes
  `docs/perf.md` (each run is kept in `docs/perf-runs/`). Machine-only checks:
  `sudo contrib/stress-readonly.sh` (queries during a real merge: lock errors?),
  `sudo contrib/regen-test.sh` (does `emerge --regen` help repositories without a metadata cache?),
  `contrib/bench-opt.sh` (opt-level 2 against 3). Results and conclusions: `docs/perf.md`.

### Start-up speed

The dashboard draws immediately and runs its checks in the background; the status line fills in as results
arrive (a few hundred ms for most, seconds for `glsa-check` and `eselect news`, which start Python).
Advisory and news results are cached by what they depend on, not by age (`preflight-glsa.cache`,
`preflight-news.cache` in the state dir): advisories by the repositories' GLSA directories and the
installed-package database, news by the news directories and your read/skip state. If nothing changed, no
command runs. If something did, the old answer is shown at once, labelled "as of HH:MM, refreshing…", and
replaced when the background check finishes. `PORT_TIMING=1 portui` prints where start-up time goes to
stderr (process start, terminal ready, first frame, each check with its duration). Switch checks off entirely with `[preflight] enabled = false`.

### Preflight (read-only startup checks)

The dashboard and `port check` run a fixed whitelist on worker threads: eix index age, unread news
(`eselect news count new`), pending `._cfg*` files, free disk space (distfiles and build dir; warns below
5 GiB), preserved libraries, and open GLSAs (`glsa-check --list affected`). Each task has a timeout
(`[preflight] timeout_secs`, default 5); anything slow, missing or failing shows as "unavailable" and is
never turned into a claim. Nothing here writes Portage state or starts emerge. `raw-emerge`,
`--version`, `--help` and every non-dashboard command run no preflight. Cost measured in a debug build
with a fake `eselect`: about 6 ms for all six tasks in parallel; with real tools the cost is dominated by
`eselect`/`glsa-check` start-up (not benchmarked here).

### `port check` speed

`port check` is quick by default; `port check --full` also runs the slow scans (`revdep-rebuild --pretend`,
`eix-test-obsolete`), which can take 20 s or more. Bare package names work for `why` and `debug vdb`
(`port why alacritty`); an ambiguous name lists the candidates.

## Development

### Building and testing

`cargo test` uses mock executables only; nothing touches a real package database. Run it in both
configurations, as CI does:

```bash
cargo test --features test-shims
cargo test --no-default-features --features test-shims
cargo clippy --all-targets --features test-shims -- -D warnings
```

### Tests that need a terminal

`tests/pty_dashboard.rs` runs the real binary in a pseudo-terminal: normal exit, panic and SIGTERM all
restore the screen, mouse capture and raw mode; Ctrl-Z does not stop it; a queued action hands the
terminal to emerge. These use feature-gated hooks (`PORT_TEST_PATH`, `PORT_TEST_STATE_DIR`,
`PORT_TEST_PANIC`) that exist only when built with `--features test-shims`, never in a normal build.
The idle dashboard is covered by a deterministic test: 30 idle seconds cause exactly one wakeup per second
and zero redraws (`tests/tui.rs`).

### Verification status

Run on the author's real Gentoo machine (Portage 3.0.83, eix XML format 16): install, update and the
dashboard work. Real output captured with `contrib/capture-fixtures.sh` lives in `tests/fixtures/real/`
and is checked by golden tests (`tests/real_fixtures.rs`):
- `emerge --pretend` of an up-to-date `@world` and of an up-to-date package (`Total: 0 packages`);
- autounmask suggestions for a live ebuild (`=app-editors/neovim-9999 **`) together with its plan line;
- `eix --xml` (version 16: masks are `<mask type="..."/>` elements, no keywords attribute, no
  `repository` attribute for the main tree);
- `portageq envvar -v` (values shell-quoted, e.g. `'"'"'` inside `EMERGE_DEFAULT_OPTS`), `emerge --info`.

The real fixtures led to three fixes: eix mask elements were ignored (everything looked unmasked),
shell-quoted envvar values were mangled, and an empty but complete plan was reported as unparseable.

Still mock-only (synthetic text in unit tests until captured): a non-empty `--pretend` plan, blockers,
slot conflicts, USE changes, REQUIRED_USE, package.mask unmasks, failed build logs
(`tests/fixtures/buildfail/`), and the progress/error lines parsed by the compact screen.

### Documents

- `docs/perf.md`: measurements, before/after tables, answers to the performance questions; raw runs in
  `docs/perf-runs/`.
- `docs/review-2026-12.md`: the polish review (findings, decisions, status).
- `tests/fixtures/real/`: real Portage/eix output and its golden summaries.
- `.github/workflows/ci.yml`: clippy with `-D warnings` and tests for both feature sets, the Rust 1.88
  check, `cargo audit`.
