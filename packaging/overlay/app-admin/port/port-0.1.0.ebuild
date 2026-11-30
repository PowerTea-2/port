# Copyright 2026
# Distributed under the terms of the MIT License

EAPI=8

# Generate CRATES with:  pycargoebuild /path/to/port   (app-portage/pycargoebuild)
CRATES=""

inherit cargo

DESCRIPTION="Friendly frontend and workflow orchestrator for Portage"
HOMEPAGE="https://example.invalid/port"
SRC_URI="${CARGO_CRATE_URIS}
	https://example.invalid/port/port-${PV}.tar.gz"

LICENSE="MIT"
# Dependent crate licenses are appended by pycargoebuild.
SLOT="0"
KEYWORDS="~amd64"

RDEPEND="
	sys-apps/portage
	app-portage/eix
"
RDEPEND+=" app-portage/gentoolkit"
BDEPEND=">=virtual/rust-1.75"

QA_FLAGS_IGNORED="usr/bin/port"

src_install() {
	cargo_src_install
	dodoc README.md
}

pkg_postinst() {
	if has_version "!app-admin/port"; then :; fi
	elog "Binary is installed as /usr/bin/port. Optional: app-portage/emlop, app-portage/gentoolkit."
}
