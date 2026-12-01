#!/bin/sh
# Installs ./target/release/port (and portui, when built with the default `tui` feature), their man
# pages and shell completions, after checking for collisions. Never overwrites an unrelated `port`.
#   cargo build --release                      # port + portui
#   cargo build --release --no-default-features   # port only (no TUI libraries)
#   ./install.sh            # or: PREFIX=$HOME/.local ./install.sh
set -eu
PREFIX="${PREFIX:-/usr/local}"
REL="$(dirname "$0")/target/release"
SRC="$REL/port"
DEST="$PREFIX/bin/port"
[ -x "$SRC" ] || { echo "build first: cargo build --release   (add --no-default-features for port only)" >&2; exit 1; }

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

# man page and completions for one installed binary (best effort: a missing directory is skipped)
extras() {
    b="$1"
    bin="$PREFIX/bin/$b"
    mkdir -p "$PREFIX/share/man/man1" && "$bin" man > "$PREFIX/share/man/man1/$b.1" 2>/dev/null && echo "  man page: $PREFIX/share/man/man1/$b.1"
    mkdir -p "$PREFIX/share/bash-completion/completions" && "$bin" completions bash > "$PREFIX/share/bash-completion/completions/$b" 2>/dev/null
    mkdir -p "$PREFIX/share/zsh/site-functions" && "$bin" completions zsh > "$PREFIX/share/zsh/site-functions/_$b" 2>/dev/null
    mkdir -p "$PREFIX/share/fish/vendor_completions.d" && "$bin" completions fish > "$PREFIX/share/fish/vendor_completions.d/$b.fish" 2>/dev/null
    echo "  completions: bash, zsh, fish"
}

install -Dm755 "$SRC" "$DEST"
echo "Installed $DEST (plain command line)"
extras port
if [ -x "$REL/portui" ]; then
    install -Dm755 "$REL/portui" "$PREFIX/bin/portui"
    echo "Installed $PREFIX/bin/portui (dashboard)"
    extras portui
    # deprecated alias for one release; replaces an old ptui binary from earlier installs
    ln -sf portui "$PREFIX/bin/ptui" && echo "Linked $PREFIX/bin/ptui -> portui (deprecated)"
else
    echo "portui not built (port only). Build it with: cargo build --release"
    if [ -L "$PREFIX/bin/ptui" ] || [ -e "$PREFIX/bin/ptui" ]; then
        echo "note: an old $PREFIX/bin/ptui remains from an earlier install" >&2
    fi
fi
first="$(command -v port 2>/dev/null || true)"
if [ -n "$first" ] && [ "$(readlink -f "$first")" != "$(readlink -f "$DEST")" ]; then
    echo "WARNING: another 'port' ($first) comes first on PATH; put $PREFIX/bin first (portui is unaffected)." >&2
fi
