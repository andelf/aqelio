#!/bin/sh
# Build + per-user install the aqelio fcitx5 addon WITHOUT cmake/ECM.
# Verified against fcitx5 5.1.24 (headers require C++20).
#
#   ./scripts/build-fcitx5-addon.sh          # build and install to ~/.local/share
#   ./scripts/build-fcitx5-addon.sh -n       # build only (no install)
#
# Loading the addon needs one fcitx5 restart (brief input interruption):
#   env FCITX_ADDON_DIRS="$HOME/.local/share/fcitx5/addon:/usr/lib/fcitx5" fcitx5 -r -d
# Make FCITX_ADDON_DIRS persistent (e.g. ~/.config/environment.d/) if you want
# it to survive reboots. Then enable the channel:
#   aqelio settings set inject.method '"fcitx5"'
set -e
here=$(cd "$(dirname "$0")/.." && pwd)
out="$here/target/fcitx5-addon"
mkdir -p "$out"

if ! pkg-config --exists Fcitx5Core; then
    echo "error: Fcitx5Core pkg-config not found — install fcitx5 (Arch: sudo pacman -S fcitx5)" >&2
    exit 1
fi

echo "compiling (C++20)…"
g++ -std=c++20 -fPIC -shared -O2 -Wall -Wextra \
    $(pkg-config --cflags Fcitx5Core) -I "$here/fcitx5-addon/src" \
    "$here/fcitx5-addon/src/aqelio.cpp" "$here/fcitx5-addon/src/factory.cpp" \
    $(pkg-config --libs Fcitx5Core) \
    -o "$out/libaqelio-fcitx5.so"

[ "$1" = "-n" ] && { echo "built: $out/libaqelio-fcitx5.so"; exit 0; }

dest="${XDG_DATA_HOME:-$HOME/.local/share}/fcitx5/addon"
mkdir -p "$dest"
install -m755 "$out/libaqelio-fcitx5.so" "$dest/libaqelio-fcitx5.so"
sed 's/@AQELIO_VERSION@/0.1.0/' "$here/fcitx5-addon/aqelio-fcitx5.conf.in" \
    > "$dest/aqelio-fcitx5.conf"
echo "installed to $dest/"
echo
echo "load it with (momentary input restart!):"
echo "  env FCITX_ADDON_DIRS=\"$dest:/usr/lib/fcitx5\" fcitx5 -r -d"
