# Copyright 2026 Gentoo Authors
# Distributed under the terms of the GNU General Public License v2
# For a personal overlay or GURU. SRC_URI is GitHub's archive of the v${PV} tag (the repository
# must be public for Portage to fetch it). CRATES: run contrib/update-crates.sh after Cargo.lock changes.

EAPI=8

CRATES="
	allocator-api2-0.2.21
	anstream-0.6.21
	anstyle-1.0.14
	anstyle-parse-0.2.7
	anstyle-query-1.1.5
	anstyle-wincon-3.0.11
	anyhow-1.0.105
	autocfg-1.5.1
	bit-set-0.5.3
	bit-vec-0.6.3
	bitflags-1.3.2
	bitflags-2.13.2
	cassowary-0.3.0
	castaway-0.2.4
	cfg-if-1.0.5
	clap-4.4.18
	clap_builder-4.4.18
	clap_complete-4.4.10
	clap_derive-4.4.7
	clap_lex-0.6.0
	clap_mangen-0.2.20
	colorchoice-1.0.5
	compact_str-0.7.1
	crossterm-0.27.0
	crossterm_winapi-0.9.1
	downcast-rs-1.2.1
	either-1.19.0
	equivalent-1.0.3
	errno-0.3.15
	fastrand-2.5.0
	filedescriptor-0.8.3
	fnv-1.0.7
	foldhash-0.1.5
	getrandom-0.2.17
	hashbrown-0.14.5
	hashbrown-0.15.5
	heck-0.4.1
	heck-0.5.0
	indexmap-2.2.6
	ioctl-rs-0.1.6
	is_terminal_polyfill-1.70.2
	itertools-0.12.1
	itertools-0.13.0
	itoa-1.0.19
	lazy_static-1.5.1
	libc-0.2.191
	libm-0.2.16
	linux-raw-sys-0.4.15
	lock_api-0.4.14
	log-0.4.21
	lru-0.12.5
	memchr-2.8.3
	memoffset-0.6.5
	mio-0.8.11
	nix-0.25.1
	num-traits-0.2.19
	once_cell-1.19.0
	once_cell_polyfill-1.70.2
	parking_lot-0.12.5
	parking_lot_core-0.9.12
	paste-1.0.15
	pin-project-lite-0.2.19
	pin-utils-0.1.1
	portable-pty-0.8.1
	ppv-lite86-0.2.21
	proc-macro2-1.0.86
	proptest-1.4.0
	quick-error-1.2.3
	quote-1.0.36
	rand-0.8.8
	rand_chacha-0.3.1
	rand_core-0.6.4
	rand_xorshift-0.3.0
	ratatui-0.26.3
	redox_syscall-0.5.18
	regex-syntax-0.8.12
	roff-0.2.2
	rustix-0.38.44
	rustversion-1.0.23
	rusty-fork-0.3.1
	ryu-1.0.23
	scopeguard-1.2.0
	serde-1.0.203
	serde_derive-1.0.203
	serde_json-1.0.143
	serde_spanned-0.6.9
	serial-0.4.0
	serial-core-0.4.0
	serial-unix-0.4.0
	serial-windows-0.4.0
	sharded-slab-0.1.7
	shared_library-0.1.9
	shell-words-1.1.1
	signal-hook-0.3.18
	signal-hook-mio-0.2.5
	signal-hook-registry-1.4.8
	smallvec-1.13.2
	stability-0.2.1
	static_assertions-1.1.0
	strsim-0.10.0
	strum-0.26.3
	strum_macros-0.26.4
	syn-2.0.60
	tempfile-3.10.1
	termios-0.2.2
	thiserror-1.0.61
	thiserror-impl-1.0.61
	thread_local-1.1.10
	toml-0.8.12
	toml_datetime-0.6.11
	toml_edit-0.22.9
	tracing-0.1.40
	tracing-attributes-0.1.31
	tracing-core-0.1.36
	tracing-subscriber-0.3.23
	unarray-0.1.4
	unicode-ident-1.0.27
	unicode-segmentation-1.11.0
	unicode-truncate-1.1.0
	unicode-width-0.1.12
	utf8parse-0.2.2
	wait-timeout-0.2.1
	wasi-0.11.1+wasi-snapshot-preview1
	winapi-0.3.9
	winapi-i686-pc-windows-gnu-0.4.0
	winapi-x86_64-pc-windows-gnu-0.4.0
	windows-link-0.2.1
	windows-sys-0.48.0
	windows-sys-0.52.0
	windows-sys-0.59.0
	windows-sys-0.61.2
	windows-targets-0.48.5
	windows-targets-0.52.6
	windows_aarch64_gnullvm-0.48.5
	windows_aarch64_gnullvm-0.52.6
	windows_aarch64_msvc-0.48.5
	windows_aarch64_msvc-0.52.6
	windows_i686_gnu-0.48.5
	windows_i686_gnu-0.52.6
	windows_i686_gnullvm-0.52.6
	windows_i686_msvc-0.48.5
	windows_i686_msvc-0.52.6
	windows_x86_64_gnu-0.48.5
	windows_x86_64_gnu-0.52.6
	windows_x86_64_gnullvm-0.48.5
	windows_x86_64_gnullvm-0.52.6
	windows_x86_64_msvc-0.48.5
	windows_x86_64_msvc-0.52.6
	winnow-0.6.8
	winreg-0.10.1
	zerocopy-0.8.27
	zerocopy-derive-0.8.27
"

inherit cargo optfeature shell-completion

DESCRIPTION="Friendly Portage frontend: plain CLI (port) and full-screen dashboard (portui)"
HOMEPAGE="https://github.com/PowerTea-2/port"
SRC_URI="
	https://github.com/PowerTea-2/port/archive/refs/tags/v${PV}.tar.gz -> ${P}.tar.gz
	${CARGO_CRATE_URIS}
"

LICENSE="MIT"
# Dependent crate licenses: run `cargo license` / pycargoebuild to fill these in accurately.
LICENSE+=" Apache-2.0 BSD MIT Unicode-DFS-2016"
SLOT="0"
KEYWORDS="~amd64"
IUSE="+tui"

RDEPEND="
	sys-apps/portage
"
BDEPEND=">=virtual/rust-1.75"

QA_FLAGS_IGNORED="usr/bin/port usr/bin/portui"

src_configure() {
	# -tui builds only the plain `port` CLI, without ratatui/crossterm.
	local myfeatures=( $(usev tui) )
	cargo_src_configure --no-default-features
}

src_install() {
	cargo_src_install
	dodoc README.md contrib/config.example.toml docs/perf.md

	local bins=( port )
	use tui && bins+=( portui )
	local b
	for b in "${bins[@]}"; do
		"${ED}/usr/bin/${b}" man > "${T}/${b}.1" || die
		doman "${T}/${b}.1"
		"${ED}/usr/bin/${b}" completions bash > "${T}/${b}" || die
		newbashcomp "${T}/${b}" "${b}"
		"${ED}/usr/bin/${b}" completions zsh > "${T}/_${b}" || die
		newzshcomp "${T}/_${b}" "_${b}"
		"${ED}/usr/bin/${b}" completions fish > "${T}/${b}.fish" || die
		newfishcomp "${T}/${b}.fish" "${b}.fish"
	done
}

pkg_postinst() {
	elog "port is the plain command line; it never opens a full-screen interface (safe in cron)."
	use tui && elog "portui is the dashboard (the old 'ptui' alias is gone; run portui)."
	optfeature "fast search, fuzzy names and 'port updates'" app-portage/eix
	optfeature "'port security' (glsa-check) and details of packages that are not installed" app-portage/gentoolkit
	optfeature "'port cpuflags'" app-portage/cpuid2cpuflags
	optfeature "history with durations from emlop" app-portage/emlop
}
