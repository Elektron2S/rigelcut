#!/bin/bash
set -euo pipefail

installer=$1
temp_dir=$(mktemp -d)
trap 'rm -rf "$temp_dir"' EXIT
home="$temp_dir/home with spaces"
export HOME=$home XDG_CONFIG_HOME="$home/.config" XDG_DATA_HOME="$home/.local/share"
unset DISPLAY WAYLAND_DISPLAY
mkdir -p "$HOME/.config/inkscape"

output=$(printf 'n\nb\nc\n' | sh "$installer" --terminal)
test "$(grep -c 'Setup — Welcome' <<< "$output")" = 2
test ! -e "$HOME/.local/bin/rigelcut"
test ! -e "$HOME/.config/inkscape/extensions"

# A per-user icon cache left by another app, with no index.theme beside it.
# GNOME trusts this cache, so the installer must rebuild it or the menu shows
# a generic icon instead of RigelCut's.
icons="$HOME/.local/share/icons/hicolor"
no_icon_in_cache() {
  if grep -aq 'rigelcut' "$icons/icon-theme.cache"; then
    printf 'Linux installer: icon cache still lists rigelcut\n' >&2
    exit 1
  fi
}
if command -v gtk-update-icon-cache >/dev/null; then
  mkdir -p "$icons/48x48/apps"
  cp assets/rigelcut.png "$icons/48x48/apps/other-app.png"
  gtk-update-icon-cache -f -t -q "$icons"
  no_icon_in_cache
  check_icon_cache=1
else
  printf 'Linux installer: gtk-update-icon-cache not found, skipping icon cache checks\n' >&2
  check_icon_cache=0
fi

check_installed() {
  test -x "$HOME/.local/bin/rigelcut"
  test -f "$HOME/.local/share/applications/rigelcut.desktop"
  grep -Fxq "Exec=\"$HOME/.local/bin/rigelcut\" %U" "$HOME/.local/share/applications/rigelcut.desktop"
  grep -Eq '^MimeType=.*[;=]x-scheme-handler/rigelcut;' "$HOME/.local/share/applications/rigelcut.desktop"
  if command -v xdg-mime >/dev/null; then
    grep -Fxq 'x-scheme-handler/rigelcut=rigelcut.desktop' "$XDG_CONFIG_HOME/mimeapps.list"
  fi
  cmp assets/rigelcut.svg "$icons/scalable/apps/rigelcut.svg"
  if [ "$check_icon_cache" = 1 ]; then
    grep -aq 'rigelcut' "$icons/icon-theme.cache"
  fi
  for file in README.md docs/README.md assets/rigelcut.svg CONTRIBUTING.md CLA.md LICENSE LICENSING.md THIRD_PARTY_NOTICES.md; do
    cmp "$file" "$HOME/.local/share/rigelcut/$file"
  done
  for screenshot in workspace.png toolpath-preview.png; do
    cmp "docs/screenshots/$screenshot" "$HOME/.local/share/rigelcut/docs/screenshots/$screenshot"
  done
  cmp inkscape/rigelcut_send.inx "$HOME/.config/inkscape/extensions/rigelcut/rigelcut_send.inx"
  cmp inkscape/rigelcut_send.py "$HOME/.config/inkscape/extensions/rigelcut/rigelcut_send.py"
}

mkdir -p "$home/bin"
printf '%s\n' '#!/bin/sh' '[ "${TEST_ZENITY_AVAILABLE:-0}" = 1 ]' > "$home/bin/zenity"
chmod +x "$home/bin/zenity"
export PATH="$home/bin:$PATH" DBUS_SESSION_BUS_ADDRESS="unix:path=$home/no-session-bus"
export TEST_ZENITY_AVAILABLE=0

output=$(printf 'next\ninstall\n\n' | env -u USER sh "$installer" --terminal)
grep -q 'Press Enter to finish RigelCut Setup' <<< "$output"
grep -Fq 'system libraries OK' <<< "$output"
grep -Fq 'No file picker. Install zenity or xdg-desktop-portal with a backend such as xdg-desktop-portal-gtk.' <<< "$output"
check_installed

sh "$installer" --uninstall
test ! -e "$HOME/.local/bin/rigelcut"
test ! -e "$HOME/.config/inkscape/extensions/rigelcut"
test ! -e "$icons/scalable/apps/rigelcut.svg"
if [ "$check_icon_cache" = 1 ]; then
  no_icon_in_cache
fi

export TEST_ZENITY_AVAILABLE=1

output=$(env -u USER sh "$installer" </dev/null)
grep -q '6/6  Done' <<< "$output"
if grep -Fq 'No file picker' <<< "$output"; then
  printf 'Linux installer warned despite having Zenity\n' >&2
  exit 1
fi
if grep -Eq 'RigelCut Setup —|\[y/N\]' <<< "$output"; then
  printf 'Non-interactive Linux install unexpectedly showed a prompt\n' >&2
  exit 1
fi
check_installed

mkdir -p "$XDG_CONFIG_HOME/rigelcut"
printf 'RigelCut settings\n' > "$XDG_CONFIG_HOME/rigelcut/settings.json"
sh "$installer" --uninstall
test "$(cat "$XDG_CONFIG_HOME/rigelcut/settings.json")" = 'RigelCut settings'
sh "$installer" --uninstall --purge
test ! -e "$XDG_CONFIG_HOME/rigelcut"

printf 'Linux installer: Back, Cancel, unset USER, non-interactive install, Inkscape extension and uninstall passed\n'
printf 'Linux installer: warns only when neither file picker is available\n'
printf 'Linux installer: only explicit purge removes RigelCut settings\n'
printf 'Linux installer: rebuilds a stale per-user icon cache on install and uninstall\n'
printf 'Linux installer: includes both README screenshots\n'
printf 'Linux installer: declares the rigelcut:// URL handler\n'
if command -v xdg-mime >/dev/null; then
  printf 'Linux installer: registers rigelcut.desktop as the default rigelcut:// handler\n'
fi
