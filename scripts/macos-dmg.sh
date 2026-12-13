#!/usr/bin/env bash
# Packt Remvia.app in ein DMG mit Verknüpfung auf „Programme“ (/Applications) zum Hineinziehen.
#
#   scripts/macos-dmg.sh <Remvia.app> <ziel.dmg>
set -euo pipefail

app=$1
dmg=$2

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
ditto "$app" "$stage/Remvia.app"
ln -s /Applications "$stage/Applications"

rm -f "$dmg"
# hdiutil scheitert auf CI-Runnern gelegentlich mit „Resource busy“.
for i in 1 2 3 4 5; do
  if hdiutil create -volname Remvia -srcfolder "$stage" -fs HFS+ -format UDZO -ov "$dmg"; then
    break
  fi
  [ "$i" = 5 ] && exit 1
  sleep $((i * 3))
done
echo "→ $dmg"
