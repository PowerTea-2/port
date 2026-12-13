#!/bin/bash
# Compares what `port update --fast` would merge with what a full `emerge -uDN @world` would, on
# this machine. Both are --pretend only: nothing is synced or merged. Run as root (port reads its
# index and Portage's caches the same way the real update does). Paste the whole output back.
#
#   sudo contrib/compare-update.sh
set -u
PORT=${PORT:-$(command -v port)}
[ "$(id -u)" = 0 ] || { echo "run as root: sudo $0"; exit 1; }
[ -x "$PORT" ] || { echo "port not found (PORT=/path/to/port $0)"; exit 1; }
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# "[ebuild  U  ] cat/pkg-1.2::repo [1.1::repo] ..." -> "cat/pkg-1.2::repo"
merges() { sed -n 's/^\[\(ebuild\|binary\)[^]]*\] *\([^ ]*\).*/\2/p' "$1" | sort -u; }

s=$(date +%s%N)
emerge --pretend --verbose --color=n --update --deep --newuse --with-bdeps=y @world >"$tmp/emerge" 2>&1
e=$(date +%s%N)
echo "== emerge -pvuDN @world: $(((e - s) / 1000000)) ms, $(merges "$tmp/emerge" | wc -l) to merge"
s=$(date +%s%N)
NO_COLOR=1 "$PORT" --no-tui update --fast --pretend >"$tmp/port" 2>&1
e=$(date +%s%N)
echo "== port update --fast --pretend: $(((e - s) / 1000000)) ms, $(merges "$tmp/port" | wc -l) to merge"
echo
echo "== port's targets and repositories"
sed -n '/^Checked /,/^Repositories:/p' "$tmp/port"
sed -n '/^Repositories:/,/^[^ ]/{/^  /p}' "$tmp/port"
echo
merges "$tmp/emerge" >"$tmp/a"
merges "$tmp/port" >"$tmp/b"
echo "== merged by both: $(comm -12 "$tmp/a" "$tmp/b" | wc -l)"
echo "== only in emerge @world (fast missed these):"
comm -23 "$tmp/a" "$tmp/b" | while read -r cpv; do
	grep -F "] $cpv" "$tmp/emerge" | head -1 | sed 's/^/  /'
done
echo "== only in port --fast:"
comm -13 "$tmp/a" "$tmp/b" | while read -r cpv; do
	grep -F "] $cpv" "$tmp/port" | head -1 | sed 's/^/  /'
done
echo
echo "== emerge @world messages (blocks, slot conflicts, masked)"
grep -E '^!!!|blocks|slot conflict|masked by' "$tmp/emerge" | head -20 | sed 's/^/  /'
echo "== port --fast messages"
grep -E '^!!!|blocks|slot conflict|masked by|did not run' "$tmp/port" | head -20 | sed 's/^/  /'
