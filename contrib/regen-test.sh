#!/bin/bash
# Phase 1.6 check: does `emerge --regen` help repositories that ship no metadata cache?
# Times eix-update and a --pretend dependency calculation before and after regenerating the
# dependency cache (written to /var/cache/edb/dep; nothing in the repositories changes).
#
#   sudo contrib/regen-test.sh
#
# Writes docs/perf-runs/regen-<date>.md. Needs root (--regen writes the cache).
set -u
[ "$(id -u)" = 0 ] || { echo "run as root: sudo $0"; exit 1; }
OUT=docs/perf-runs/regen-$(date -u +%Y-%m-%d-%H%M).md
mkdir -p docs/perf-runs
JOBS=${JOBS:-$(nproc)}

nocache=()
while read -r name path; do
	[ -d "$path/metadata/md5-cache" ] || nocache+=("$name ($path)")
done < <(portageq get_repos / | tr ' ' '\n' | while read -r r; do echo "$r $(portageq get_repo_path / "$r")"; done)

t() { local s; s=$(date +%s.%N); "$@" >/dev/null 2>&1; awk -v a="$s" -v b="$(date +%s.%N)" 'BEGIN{printf "%.1f", b-a}'; }

echo "repositories without metadata/md5-cache: ${nocache[*]:-none}"
eix1=$(command -v eix-update >/dev/null && t eix-update || echo n/a)
pre1=$(t emerge --pretend --quiet --update --deep --newuse @world)
regen=$(t emerge --regen --jobs="$JOBS" --load-average="$JOBS" --quiet)
eix2=$(command -v eix-update >/dev/null && t eix-update || echo n/a)
pre2=$(t emerge --pretend --quiet --update --deep --newuse @world)

{
	echo "# emerge --regen for repositories without a metadata cache"
	echo
	echo "- date: $(date -u +%Y-%m-%dT%H:%MZ)"
	echo "- Portage: $(emerge --version | head -n1)"
	echo "- repositories without metadata/md5-cache: ${nocache[*]:-none}"
	echo "- emerge --regen --jobs=$JOBS: ${regen} s"
	echo
	echo "| | Before (s) | After (s) |"
	echo "| :--- | ---: | ---: |"
	echo "| eix-update | $eix1 | $eix2 |"
	echo "| emerge --pretend @world | $pre1 | $pre2 |"
	echo
	echo "If 'after' is clearly lower and --regen is cheaper than the saving over a few updates, port should"
	echo "offer --regen after syncing these repositories."
} >"$OUT"
echo "wrote $OUT"
