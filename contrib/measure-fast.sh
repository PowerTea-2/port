#!/bin/bash
# Read-only measurements for a "fast mode": where do sync, lookup and resolution time go?
# No root, nothing synced, merged or written outside a temp dir. Takes ~1 minute (two emerge
# --pretend runs). Paste the whole output back.
#
#   contrib/measure-fast.sh
set -u
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
LOG=/var/log/emerge.log
ms() { local s e; s=$(date +%s%N); "$@" >/dev/null 2>&1; e=$(date +%s%N); echo $(((e - s) / 1000000)); }

echo "== machine"
echo "cpu: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2-) ($(nproc) threads)"
echo "portage: $(emerge --version 2>/dev/null | head -1)"
echo "installed packages: $(ls -d /var/db/pkg/*/*/ 2>/dev/null | wc -l)"
echo "python for emerge: $(head -1 "$(command -v emerge)" 2>/dev/null)"
p=$(ls -d /var/db/pkg/sys-apps/portage-*/ 2>/dev/null | head -1)
[ -n "$p" ] && echo "portage PYTHON_TARGETS: $(tr ' ' '\n' <"$p/USE" | grep -E '^python_targets_|^pypy' | tr '\n' ' ')"
echo "pypy3: $(command -v pypy3 || echo no)"

echo
echo "== repositories (repos.conf)"
printf '%-18s %-6s %-8s %-10s %s\n' repo type cache ebuilds location
cat /usr/share/portage/config/repos.conf /etc/portage/repos.conf 2>/dev/null >"$TMP/rc"
[ -d /etc/portage/repos.conf ] && cat /etc/portage/repos.conf/* >>"$TMP/rc" 2>/dev/null
awk -F' *= *' '/^\[/{r=substr($0,2,length($0)-2)} $1=="location"{loc[r]=$2} $1=="sync-type"{t[r]=$2}
	END{for (r in loc) if (r!="DEFAULT") print r, (t[r]==""?"local":t[r]), loc[r]}' "$TMP/rc" | sort -u |
	while read -r r t loc; do
		c=no; [ -d "$loc/metadata/md5-cache" ] && c=md5
		n=$(find "$loc" -mindepth 3 -maxdepth 3 -name '*.ebuild' 2>/dev/null | wc -l)
		printf '%-18s %-6s %-8s %-10s %s\n' "$r" "$t" "$c" "$n" "$loc"
		echo "$loc" >>"$TMP/locs"
	done
echo "edb dep cache (metadata Portage generated for repos without md5-cache): $(du -sh /var/cache/edb/dep 2>/dev/null | cut -f1)"

echo
echo "== sync durations from emerge.log (last 5 syncs per repository, seconds)"
if [ -r "$LOG" ]; then
	tail -c 20000000 "$LOG" | awk -F': ' '
		/>>> Syncing repository/ {r=$0; sub(/.*Syncing repository ./, "", r); sub(/[^a-zA-Z0-9_-].*/, "", r); start[r]=$1+0}
		/=== Sync completed for/ {r=$0; sub(/.*Sync completed for /, "", r); sub(/[ \t\r]+$/, "", r); if (r in start) {d[r]=d[r] " " ($1-start[r]); delete start[r]}}
		END {for (r in d) {n=split(d[r], a, " "); s=""; for (i=(n>5?n-4:1); i<=n; i++) s=s a[i] " "; printf "  %-18s %s\n", r, s}}' | sort
	echo "  whole runs (first repo start -> last repo done, last 5):"
	tail -c 20000000 "$LOG" | awk -F': ' '
		/>>> Syncing repository/ {t=$1+0; if (!run || t-last > 600) {if (run) print "    " last-first; first=t; run=1} last=t}
		/=== Sync completed for/ {last=$1+0}
		END {if (run) print "    " last-first}' | tail -5
else echo "  $LOG not readable"; fi

echo
echo "== metadata cache read cost (what a port index build would read)"
for loc in $(sort -u "$TMP/locs" 2>/dev/null); do
	[ -d "$loc/metadata/md5-cache" ] || continue
	n=$(find "$loc/metadata/md5-cache" -type f | wc -l)
	t=$(ms bash -c "find '$loc/metadata/md5-cache' -type f -print0 | xargs -0 cat")
	echo "  $loc: $n entries, read all in ${t} ms (warm cache)"
done

echo
echo "== lookups today"
command -v eix >/dev/null && {
	echo "  eix -s vim:           $(ms eix -s vim) ms"
	echo "  eix -u --only-names:  $(ms eix -u --only-names) ms"
	echo "  eix-update (to temp): $(ms timeout 300 eix-update -q -o "$TMP/eix.cache") ms"
}
echo "  portageq best_visible: $(ms portageq best_visible / app-editors/vim) ms"
echo "  python + portage import: $(ms python3 -c 'import portage') ms"

echo
echo "== resolution today (emerge --pretend, read-only)"
s=$(date +%s%N)
emerge --pretend --quiet --update --deep --newuse @world >"$TMP/full" 2>&1
e=$(date +%s%N)
echo "  full   -uDN @world:              $(((e - s) / 1000000)) ms, $(grep -c '^\[' "$TMP/full") package(s)"
s=$(date +%s%N)
emerge --pretend --quiet --update --deep --newuse --dynamic-deps=n @world >"$TMP/nodyn" 2>&1
e=$(date +%s%N)
echo "  full, --dynamic-deps=n:          $(((e - s) / 1000000)) ms, $(grep -c '^\[' "$TMP/nodyn") package(s)"
if command -v eix >/dev/null; then
	mapfile -t up < <(eix -u --only-names 2>/dev/null | grep /)
	if [ ${#up[@]} -gt 0 ]; then
		s=$(date +%s%N)
		emerge --pretend --quiet --update --oneshot "${up[@]}" >"$TMP/targeted" 2>&1
		e=$(date +%s%N)
		echo "  targeted -u <${#up[@]} with new versions>: $(((e - s) / 1000000)) ms, $(grep -c '^\[' "$TMP/targeted") package(s)"
		echo "  in full but not in targeted:"
		diff <(grep '^\[' "$TMP/full" | sed 's/^\[[^]]*\] //; s/ .*//' | sort) <(grep '^\[' "$TMP/targeted" | sed 's/^\[[^]]*\] //; s/ .*//' | sort) | grep '^<' | sed 's/^</   /' | head -20
	else
		echo "  targeted: nothing has a new version right now (eix -u is empty)"
	fi
fi
echo
echo "done"
