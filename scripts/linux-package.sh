#!/usr/bin/env bash
# Baut die Linux-Pakete aus fertigen Release-Binärdateien.
#
#   scripts/linux-package.sh <bin-ordner> <version> <ausgabe-ordner>
#
# Ergebnis:
#   remvia_<version>_<arch>.deb    Debian/Ubuntu, installiert nach /usr/lib/remvia
#   remvia-linux-<arch>.tar.gz     andere Distributionen, mit install.sh für ~/.local
#
# Der Name der Desktop-Datei („remvia.desktop“) bestimmt die App-ID, unter der
# das Portal die Bildschirmfreigabe speichert. Nicht umbenennen, sonst fragt
# der Desktop nach einem Update erneut nach.
set -euo pipefail
umask 022

bin=$(cd "$1" && pwd)
version=$2
out=$(mkdir -p "$3" && cd "$3" && pwd)
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

for f in remvia-agent remvia-ui; do
  [[ -x "$bin/$f" ]] || { echo "$bin/$f fehlt" >&2; exit 1; }
done

deb_arch=$(dpkg --print-architecture 2>/dev/null || echo amd64)
case $(uname -m) in
  x86_64) arch=x86_64 ;;
  aarch64) arch=arm64 ;;
  *) arch=$(uname -m) ;;
esac

desktop() { # $1 = Exec-Pfad
  cat <<EOF
[Desktop Entry]
Type=Application
Name=Remvia
GenericName=Fernwartung
Comment=Dieses Gerät fernwarten lassen oder andere Geräte fernsteuern
Exec=$1
Icon=remvia
Terminal=false
Categories=Network;RemoteAccess;
Keywords=Fernwartung;Remote;Desktop;
StartupWMClass=remvia
EOF
}

# ------------------------------------------------------------------ .deb
pkg=$work/deb
install -Dm755 "$bin/remvia-agent" "$pkg/usr/lib/remvia/remvia-agent"
install -Dm755 "$bin/remvia-ui" "$pkg/usr/lib/remvia/remvia-ui"
strip --strip-unneeded "$pkg/usr/lib/remvia/"* 2>/dev/null || true
mkdir -p "$pkg/usr/bin"
ln -s ../lib/remvia/remvia-agent "$pkg/usr/bin/remvia-agent"
mkdir -p "$pkg/usr/share/applications"
desktop /usr/lib/remvia/remvia-agent > "$pkg/usr/share/applications/remvia.desktop"
install -Dm644 "$root/crates/remvia-ui/assets/remvia.svg" "$pkg/usr/share/icons/hicolor/scalable/apps/remvia.svg"
install -Dm644 "$root/LICENSE" "$pkg/usr/share/doc/remvia/copyright"

# Abhängigkeiten aus den gelinkten Bibliotheken ermitteln.
mkdir -p "$work/shlibs/debian"
echo "Source: remvia" > "$work/shlibs/debian/control"
depends=$(cd "$work/shlibs" && dpkg-shlibdeps -O "$pkg/usr/lib/remvia/remvia-agent" "$pkg/usr/lib/remvia/remvia-ui" 2>/dev/null \
  | sed -n 's/^shlibs:Depends=//p')
[[ -n "$depends" ]] || { echo "dpkg-shlibdeps lieferte keine Abhängigkeiten" >&2; exit 1; }

mkdir -p "$pkg/DEBIAN"
cat > "$pkg/DEBIAN/control" <<EOF
Package: remvia
Version: $version
Architecture: $deb_arch
Maintainer: Sascha Jelinek <9048534+Man-in-Black@users.noreply.github.com>
Installed-Size: $(du -sk "$pkg/usr" | cut -f1)
Depends: $depends
Recommends: xdg-desktop-portal, pipewire
Section: net
Priority: optional
Homepage: https://github.com/Man-in-Black/remvia
Description: Selbst gehostete Fernwartung
 Agent und Viewer von Remvia: dieses Gerät fernwarten lassen oder andere
 Geräte fernsteuern. Bildschirmaufnahme und Eingaben über xdg-desktop-portal
 (Wayland und X11) und PipeWire.
EOF
deb=$out/remvia_${version}_${deb_arch}.deb
dpkg-deb --root-owner-group --build "$pkg" "$deb" >/dev/null
echo "$deb"

# ------------------------------------------------------------------ tar.gz
tdir=$work/tar/remvia
install -Dm755 "$pkg/usr/lib/remvia/remvia-agent" "$tdir/remvia-agent"
install -Dm755 "$pkg/usr/lib/remvia/remvia-ui" "$tdir/remvia-ui"
install -Dm644 "$root/crates/remvia-ui/assets/remvia.svg" "$tdir/remvia.svg"
cat > "$tdir/install.sh" <<'EOF'
#!/bin/sh
# Installiert Remvia für den aktuellen Benutzer nach ~/.local (ohne Root).
#   ./install.sh             installieren bzw. aktualisieren
#   ./install.sh --autostart zusätzlich bei der Anmeldung starten
set -eu
here=$(cd "$(dirname "$0")" && pwd)
lib="$HOME/.local/lib/remvia"
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
icons="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"
pkill -x remvia-ui 2>/dev/null || true
pkill -x remvia-agent 2>/dev/null || true
mkdir -p "$lib" "$apps" "$icons"
for f in remvia-agent remvia-ui; do
  cp "$here/$f" "$lib/$f.neu" && chmod 755 "$lib/$f.neu" && mv -f "$lib/$f.neu" "$lib/$f"
done
cp "$here/remvia.svg" "$icons/remvia.svg"
sed "s|@EXEC@|$lib/remvia-agent|" > "$apps/remvia.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Remvia
GenericName=Fernwartung
Comment=Dieses Gerät fernwarten lassen oder andere Geräte fernsteuern
Exec=@EXEC@
Icon=remvia
Terminal=false
Categories=Network;RemoteAccess;
Keywords=Fernwartung;Remote;Desktop;
StartupWMClass=remvia
DESKTOP
if [ "${1:-}" = "--autostart" ]; then
  mkdir -p "${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
  cp "$apps/remvia.desktop" "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/remvia.desktop"
fi
command -v update-desktop-database >/dev/null && update-desktop-database "$apps" 2>/dev/null || true
echo "Remvia installiert nach $lib – Start über das Anwendungsmenü („Remvia“)."
EOF
chmod 755 "$tdir/install.sh"
tgz=$out/remvia-linux-$arch.tar.gz
tar -C "$work/tar" --owner=0 --group=0 -czf "$tgz" remvia
echo "$tgz"
