#!/bin/bash
set -euo pipefail

src="$(cd "$(dirname "$0")" && pwd)"
app="$HOME/Applications/RigelCut.app"
ext="$HOME/Library/Application Support/org.inkscape.Inkscape/config/inkscape/extensions/rigelcut"

mkdir -p "$HOME/Applications" "$ext"
/usr/bin/ditto "$src/RigelCut.app" "$app"
cp "$src/inkscape/rigelcut_send.inx" "$src/inkscape/rigelcut_send.py" "$ext/"

printf 'Installed %s. Open it once in Finder to register rigelcut://, then restart Inkscape.\n' "$app"
