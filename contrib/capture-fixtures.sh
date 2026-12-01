#!/bin/bash
# Records real Portage/eix output as test fixtures (Phase 0). Run on a Gentoo machine:
#
#   contrib/capture-fixtures.sh [OUTDIR]          # default: tests/fixtures/real
#
# Read-only: every emerge call uses --pretend; nothing is merged, synced or written under
# /etc/portage. Scenarios that need a specific package are taken from the environment and
# skipped when unset (pick atoms that produce that situation on YOUR machine right now):
#
#   CAPTURE_MASKED=cat/pkg     a ~arch-only or package.masked package (autounmask output)
#   CAPTURE_BLOCKER=cat/pkg    an atom that triggers a blocker
#   CAPTURE_SLOT=cat/pkg       an atom that triggers a slot conflict
#   CAPTURE_USE="cat/pkg"      an installed package; captured as USE="-<first flag>" emerge -pv
#   CAPTURE_BUILDLOG=PATH      a failed build.log (default: newest under PORTAGE_TMPDIR)
#   CAPTURE_EIX="vim firefox"  eix queries
#
# Each file starts with a header (# portage: / # captured: / # scenario:), then the output.
# The host name, your user name and home directory are replaced. Review before committing.
set -u
OUT=${1:-tests/fixtures/real}
mkdir -p "$OUT"

PORTAGE_VER=$(emerge --version 2>/dev/null | head -n1)
DATE=$(date -u +%Y-%m-%dT%H:%MZ)
HOST=$(hostname 2>/dev/null || cat /etc/hostname 2>/dev/null)
ME=${SUDO_USER:-${USER:-}}
MYHOME=$(getent passwd "$ME" 2>/dev/null | cut -d: -f6)

scrub() {
	local sedargs=()
	[ -n "$HOST" ] && [ "${#HOST}" -gt 2 ] && sedargs+=(-e "s/${HOST//./\\.}/HOSTNAME/g")
	[ -n "$MYHOME" ] && [ "${#MYHOME}" -gt 1 ] && sedargs+=(-e "s#${MYHOME}#/home/USER#g")
	[ -n "$ME" ] && [ "$ME" != root ] && [ "${#ME}" -gt 2 ] && sedargs+=(-e "s/\\b${ME}\\b/USER/g")
	# strip ANSI colour codes
	sedargs+=(-e 's/\x1b\[[0-9;]*[A-Za-z]//g')
	sed "${sedargs[@]}"
}

# capture NAME SCENARIO COMMAND...
capture() {
	local name=$1 scenario=$2
	shift 2
	local f="$OUT/$name"
	{
		echo "# portage: $PORTAGE_VER"
		echo "# captured: $DATE"
		echo "# scenario: $scenario"
		echo "# command: $*"
		NOCOLOR=true "$@" 2>&1 </dev/null
		echo "# exit: $?"
	} | scrub >"$f"
	echo "wrote $f"
}

capture pretend-world.txt "plain world update preview" emerge --pretend --verbose --update --deep --newuse @world
capture pretend-nothing.txt "nothing to merge" emerge --pretend --verbose --update sys-apps/portage

if [ -n "${CAPTURE_MASKED:-}" ]; then
	capture pretend-autounmask.txt "autounmask suggestions" emerge --pretend --verbose --autounmask=y --autounmask-write=n "$CAPTURE_MASKED"
else echo "skip autounmask (set CAPTURE_MASKED)"; fi
if [ -n "${CAPTURE_BLOCKER:-}" ]; then
	capture pretend-blocker.txt "blocker" emerge --pretend --verbose "$CAPTURE_BLOCKER"
else echo "skip blocker (set CAPTURE_BLOCKER)"; fi
if [ -n "${CAPTURE_SLOT:-}" ]; then
	capture pretend-slotconflict.txt "slot conflict" emerge --pretend --verbose "$CAPTURE_SLOT"
else echo "skip slot conflict (set CAPTURE_SLOT)"; fi
if [ -n "${CAPTURE_USE:-}" ]; then
	flag=$(portageq metadata / installed "$(portageq best_version / "$CAPTURE_USE")" IUSE 2>/dev/null | tr ' ' '\n' | sed 's/^[+-]//' | grep -v '^$' | head -n1)
	if [ -n "$flag" ]; then
		capture pretend-usechange.txt "USE change (-$flag)" env USE="-$flag" emerge --pretend --verbose --oneshot "$CAPTURE_USE"
	fi
else echo "skip USE change (set CAPTURE_USE)"; fi

for q in ${CAPTURE_EIX:-vim firefox}; do
	command -v eix >/dev/null && capture "eix-$q.xml" "eix --xml $q" eix --xml "$q"
done

capture info.txt "emerge --info" emerge --info
capture envvar.txt "portageq envvar -v" portageq envvar -v MAKEOPTS EMERGE_DEFAULT_OPTS FEATURES ACCEPT_KEYWORDS PORTAGE_TMPDIR DISTDIR PKGDIR

LOG=${CAPTURE_BUILDLOG:-}
if [ -z "$LOG" ]; then
	TMP=$(portageq envvar PORTAGE_TMPDIR 2>/dev/null)/portage
	LOG=$(ls -t "$TMP"/*/*/temp/build.log 2>/dev/null | head -n1)
fi
if [ -n "$LOG" ] && [ -r "$LOG" ]; then
	capture buildfail-tail.txt "tail of a failed build log ($LOG)" tail -n 200 "$LOG"
else echo "skip build log (set CAPTURE_BUILDLOG)"; fi

echo
echo "Now run:  UPDATE_GOLDEN=1 cargo test --features test-shims --test real_fixtures"
echo "and review tests/fixtures/real/*.golden before committing."
