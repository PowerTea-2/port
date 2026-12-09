#!/bin/bash
# Times port's index and fast mode against eix and emerge on this machine. Run as root: it builds
# /var/cache/port/index.bin. Nothing is synced or merged (the update part is --pretend only).
# Takes about a minute (two dependency calculations). Paste the whole output back.
#
#   sudo contrib/measure-index.sh
set -u
PORT=${PORT:-$(command -v port)}
[ "$(id -u)" = 0 ] || { echo "run as root: sudo $0"; exit 1; }
[ -x "$PORT" ] || { echo "port not found (PORT=/path/to/port $0)"; exit 1; }
ms() { local s e; s=$(date +%s%N); "$@" >/dev/null 2>&1; e=$(date +%s%N); echo $(((e - s) / 1000000)); }
# median of 9 runs, in ms
med() { for _ in 1 2 3 4 5 6 7 8 9; do ms "$@"; done | sort -n | sed -n 5p; }
user=${SUDO_USER:-nobody}
as_user() { runuser -u "$user" -- "$@"; }

echo "== port: $("$PORT" --version 2>/dev/null)   user for read-only runs: $user"
echo
echo "== index build"
rm -f /var/cache/port/index.bin
echo "  cold build (no index): $(ms "$PORT" --no-tui index) ms"
echo "  rebuild:               $(ms "$PORT" --no-tui index) ms"
"$PORT" --no-tui index --status | sed 's/^/  /'
echo
echo "== lookups (median of 9, ms)        eix    port(user)"
for q in vim python zzz; do
	printf '  search %-24s %6s %6s\n' "$q" "$(med eix -s "$q")" "$(med as_user "$PORT" --no-tui search "$q")"
done
printf '  %-31s %6s %6s\n' "info app-editors/vim" "$(med eix -e vim)" "$(med as_user "$PORT" --no-tui info app-editors/vim)"
printf '  %-31s %6s %6s\n' "updates (eix -u)" "$(med eix -u)" "$(med as_user "$PORT" --no-tui updates)"
echo "  port updates:"
as_user "$PORT" --no-tui updates | sed 's/^/    /' | head -25
echo
echo "== resolution (one run each, ms)"
echo "  emerge -puDN @world:         $(ms emerge --pretend --update --deep --newuse @world)"
s=$(date +%s%N)
"$PORT" --no-tui update --fast --pretend >"/tmp/port-fast.$$" 2>&1
e=$(date +%s%N)
echo "  port update --fast --pretend: $(((e - s) / 1000000))"
sed 's/^/    /' "/tmp/port-fast.$$" | grep -v '^    *$' | tail -30
rm -f "/tmp/port-fast.$$"
echo
echo "== gentoo sync type: $(sed -n '/^\[gentoo\]/,/^\[/{s/^sync-type *= *//p}' /usr/share/portage/config/repos.conf /etc/portage/repos.conf /etc/portage/repos.conf/* 2>/dev/null | tail -1)"
