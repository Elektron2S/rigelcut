#!/bin/bash
set -euo pipefail

stage=$1
version=$2
output=$3
src="$(cd "$(dirname "$0")" && pwd)"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
root="$work/root"
ext="$root/Library/Application Support/org.inkscape.Inkscape/config/inkscape/extensions/rigelcut"
resources="$work/resources"
mkdir -p "$root/Applications" "$ext" "$resources"
ditto "$stage/RigelCut.app" "$root/Applications/RigelCut.app"
scheme=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleURLTypes:0:CFBundleURLSchemes:0' \
  "$root/Applications/RigelCut.app/Contents/Info.plist")
if [ "$scheme" != rigelcut ]; then
  printf 'RigelCut.app does not declare the rigelcut URL scheme.\n' >&2
  exit 1
fi
install -m 644 "$stage/inkscape/rigelcut_send.inx" "$stage/inkscape/rigelcut_send.py" "$ext/"
install -m 644 "$src/macos-welcome.html" "$src/macos-conclusion.html" "$resources/"

components="$work/components.plist"
pkgbuild --analyze --root "$root" "$components"
plutil -replace 0.BundleIsRelocatable -bool false "$components"
plutil -replace 0.BundleIsVersionChecked -bool false "$components"
pkgbuild --root "$root" --install-location / --component-plist "$components" \
  --identifier io.github.elektron2s.rigelcut --version "$version" "$work/rigelcut-component.pkg"
archs=$(lipo -archs "$root/Applications/RigelCut.app/Contents/MacOS/rigelcut")
sed "s/@HOST_ARCHITECTURES@/${archs// /,}/" "$src/macos-distribution.xml" > "$work/Distribution"
productbuild --distribution "$work/Distribution" --resources "$resources" --package-path "$work" "$output"
