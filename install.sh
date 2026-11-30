#!/bin/sh
# Installs ./target/release/port after checking for collisions. Never overwrites an unrelated `port`.
set -eu
PREFIX="${PREFIX:-/usr/local}"
SRC="$(dirname "$0")/target/release/port"
DEST="$PREFIX/bin/port"
[ -x "$SRC" ] || { echo "build first: RUSTFLAGS=\"-C target-cpu=native\" cargo build --release" >&2; exit 1; }

existing="$(command -v port 2>/dev/null || true)"
for cand in "$existing" "$DEST"; do
    [ -n "$cand" ] && [ -e "$cand" ] || continue
    if "$cand" --version 2>/dev/null | grep -q '^port [0-9]' && "$cand" raw-emerge --help >/dev/null 2>&1 </dev/null; then
        continue # looks like an earlier install of this tool
    fi
    echo "Refusing to install: an unrelated executable already exists: $cand" >&2
    real="$(readlink -f "$cand")"
    echo "  resolved path: $real" >&2
    if command -v qfile >/dev/null 2>&1; then echo "  owner: $(qfile "$real" 2>/dev/null || echo unknown)" >&2
    elif command -v equery >/dev/null 2>&1; then echo "  owner: $(equery -q belongs "$real" 2>/dev/null || echo unknown)" >&2
    else echo "  owner: unknown (install app-portage/portage-utils or gentoolkit)" >&2; fi
    echo "Alternative: PREFIX=\$HOME/.local $0   (and put \$HOME/.local/bin first in PATH)" >&2
    exit 2
done
install -Dm755 "$SRC" "$DEST"
echo "Installed $DEST"
# Unambiguous alias, always safe to use even if another `port` wins on PATH.
[ -x "$(dirname "$SRC")/ptui" ] && install -Dm755 "$(dirname "$SRC")/ptui" "$PREFIX/bin/ptui" && echo "Installed $PREFIX/bin/ptui"
first="$(command -v port 2>/dev/null || true)"
if [ -n "$first" ] && [ "$(readlink -f "$first")" != "$(readlink -f "$DEST")" ]; then
    echo "WARNING: another 'port' ($first) comes first on PATH; use 'ptui' or put $PREFIX/bin first." >&2
fi
