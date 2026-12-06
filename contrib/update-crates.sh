#!/bin/sh
# Rewrites the CRATES list of the ebuild(s) in packaging/overlay/app-admin/port/ from Cargo.lock.
# Portage builds offline from that list, so run this after every Cargo.lock change.
# (tests/ebuild.rs fails when they differ.)  Usage: contrib/update-crates.sh
set -eu
cd "$(dirname "$0")/.."
crates=$(awk '
	/^\[\[package\]\]/ { name = ""; ver = "" }
	/^name = /    { gsub(/"/, "", $3); name = $3 }
	/^version = / { gsub(/"/, "", $3); ver = $3 }
	/^source = "registry\+/ { print "\t" name "-" ver }
' Cargo.lock | sort)
for e in packaging/overlay/app-admin/port/*.ebuild; do
	awk -v list="$crates" '
		/^CRATES="$/ { print; print list; skip = 1; next }
		skip && /^"$/ { skip = 0 }
		!skip { print }
	' "$e" > "$e.new"
	mv "$e.new" "$e"
	echo "updated $e ($(printf '%s\n' "$crates" | wc -l) crates)"
done
