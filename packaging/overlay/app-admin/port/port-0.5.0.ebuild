# Copyright 2026 Gentoo Authors
# Distributed under the terms of the GNU General Public License v2
# For a personal overlay or GURU. SRC_URI is GitHub's archive of the v${PV} tag (the repository
# must be public for Portage to fetch it). CRATES: run contrib/update-crates.sh after Cargo.lock changes.

EAPI=8

CRATES="
	allocator-api2-0.2.22
	anstream-1.0.1
	anstyle-1.0.15
	anstyle-parse-1.0.1
	anstyle-query-1.1.6
	anstyle-wincon-3.0.12
	anyhow-1.0.105
	approx-0.5.1
	autocfg-1.5.1
	bit-set-0.5.3
	bit-vec-0.6.3
	bitflags-1.3.2
	bitflags-2.13.2
	by_address-1.2.1
	castaway-0.2.4
	cfg-if-1.0.5
	cfg_aliases-0.1.1
	clap-4.6.10
	clap_builder-4.6.10
	clap_complete-4.6.12
	clap_derive-4.6.9
	clap_lex-1.1.2
	clap_mangen-0.2.33
	colorchoice-1.0.6
	compact_str-0.9.1
	convert_case-0.10.0
	crossterm-0.29.0
	crossterm_winapi-0.9.1
	darling-0.24.1
	darling_core-0.24.1
	darling_macro-0.24.1
	deranged-0.5.9
	derive_more-2.1.1
	derive_more-impl-2.1.1
	document-features-0.2.12
	downcast-rs-1.2.1
	either-1.19.0
	equivalent-1.0.3
	errno-0.3.15
	fastrand-2.5.0
	filedescriptor-0.8.3
	fnv-1.0.7
	foldhash-0.2.0
	getrandom-0.2.17
	getrandom-0.4.3
	hashbrown-0.17.2
	heck-0.5.0
	ident_case-1.0.1
	indexmap-2.14.2
	indoc-2.0.8
	instability-0.3.14
	is_terminal_polyfill-1.70.2
	itertools-0.14.0
	itoa-1.0.19
	kasuari-0.4.13
	lazy_static-1.5.1
	libc-0.2.191
	libm-0.2.16
	line-clipping-0.3.8
	linux-raw-sys-0.12.1
	litrs-1.1.0
	lock_api-0.4.14
	log-0.4.35
	lru-0.18.5
	memchr-2.8.4
	mio-1.2.5
	nix-0.28.0
	num-conv-0.2.2
	num-traits-0.2.19
	num_threads-0.1.8
	once_cell-1.21.4
	once_cell_polyfill-1.70.2
	palette-0.7.7
	palette_derive-0.7.7
	palette_math-0.7.7
	parking_lot-0.12.5
	parking_lot_core-0.9.12
	pin-project-lite-0.2.19
	portable-atomic-1.15.0
	portable-pty-0.9.0
	powerfmt-0.2.1
	ppv-lite86-0.2.21
	proc-macro2-1.0.107
	proptest-1.4.0
	quick-error-1.2.3
	quote-1.0.47
	r-efi-6.0.0
	rand-0.8.8
	rand_chacha-0.3.1
	rand_core-0.6.4
	rand_xorshift-0.3.0
	ratatui-0.30.2
	ratatui-core-0.1.2
	ratatui-crossterm-0.1.2
	ratatui-widgets-0.3.2
	redox_syscall-0.5.18
	regex-syntax-0.8.12
	roff-1.1.1
	rustc_version-0.4.1
	rustix-1.1.6
	rustversion-1.0.23
	rusty-fork-0.3.1
	ryu-1.0.23
	scopeguard-1.2.0
	semver-1.0.28
	serde-1.0.229
	serde_core-1.0.229
	serde_derive-1.0.229
	serde_json-1.0.156
	serde_spanned-0.6.9
	serial2-0.2.39
	sharded-slab-0.1.7
	shared_library-0.1.9
	shell-words-1.1.1
	signal-hook-0.3.18
	signal-hook-mio-0.2.5
	signal-hook-registry-1.4.9
	smallvec-1.16.6
	static_assertions-1.1.0
	strsim-0.11.1
	strum-0.28.0
	strum_macros-0.28.0
	syn-2.0.119
	syn-3.0.10
	tempfile-3.27.0
	thiserror-1.0.69
	thiserror-2.0.21
	thiserror-impl-1.0.69
	thiserror-impl-2.0.21
	thread_local-1.1.10
	time-0.3.55
	time-core-0.1.9
	toml-0.8.23
	toml_datetime-0.6.11
	toml_edit-0.22.27
	toml_write-0.1.2
	tracing-0.1.44
	tracing-attributes-0.1.31
	tracing-core-0.1.36
	tracing-subscriber-0.3.23
	unarray-0.1.4
	unicode-ident-1.0.27
	unicode-segmentation-1.13.3
	unicode-truncate-2.0.1
	unicode-width-0.2.0
	utf8parse-0.2.2
	wait-timeout-0.2.1
	wasi-0.11.1+wasi-snapshot-preview1
	winapi-0.3.9
	winapi-i686-pc-windows-gnu-0.4.0
	winapi-x86_64-pc-windows-gnu-0.4.0
	windows-link-0.101.0
	windows-link-0.2.1
	windows-sys-0.101.0
	windows-sys-0.61.2
	winnow-0.7.15
	winreg-0.10.1
	zerocopy-0.8.66
	zerocopy-derive-0.8.66
	zmij-1.0.23
"

RUST_MIN_VER="1.88.0"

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
