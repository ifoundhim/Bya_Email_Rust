#!/bin/sh
# Install Bya Mail for the current user (no root needed):
#   ./install.sh               -> ~/.local/{bin,share/applications,share/icons}
#   PREFIX=/usr/local sudo -E ./install.sh   system-wide
# Uninstall: ./install.sh --uninstall
set -eu
cd "$(dirname "$0")"
PREFIX="${PREFIX:-$HOME/.local}"
BIN="$PREFIX/bin"
APPS="$PREFIX/share/applications"
ICONS="$PREFIX/share/icons/hicolor/512x512/apps"
ID=com.byamail.ByaMail

if [ "${1:-}" = "--uninstall" ]; then
    rm -f "$BIN/bya-gui" "$BIN/bya" "$APPS/$ID.desktop" "$ICONS/$ID.png"
    echo "Removed Bya Mail from $PREFIX (your mail profile in ~/.bya is kept)"
    exit 0
fi

mkdir -p "$BIN" "$APPS" "$ICONS"
install -m 755 bya-gui bya "$BIN/"
install -m 644 "$ID.png" "$ICONS/$ID.png"
sed "s|^Exec=bya-gui|Exec=$BIN/bya-gui|" "$ID.desktop" > "$APPS/$ID.desktop"
chmod 644 "$APPS/$ID.desktop"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$APPS" || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$PREFIX/share/icons/hicolor" || true
echo "Installed Bya Mail to $PREFIX (launch it from your app menu, or run bya-gui)"
case ":$PATH:" in *":$BIN:"*) ;; *) echo "note: $BIN is not on your PATH" ;; esac
