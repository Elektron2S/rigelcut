#!/usr/bin/env bash
# RigelCut installer (Linux).
#
# Works two ways:
#   - from the source folder: builds RigelCut with Rust, then installs it
#   - from a release bundle (RigelCut-*-linux-x86_64.run, made by
#     packaging/make-installer.sh): installs the prebuilt bin/rigelcut, no
#     compiler or Rust needed
#
#   ./install.sh               install for the current user
#   ./install.sh -y            same, answer "yes" to every question
#   ./install.sh --uninstall   remove RigelCut (keeps your settings)
#   ./install.sh --uninstall --purge   also remove RigelCut settings
#
# Installs (no root needed, except for the optional steps it asks about):
#   ~/.local/bin/rigelcut                                  the program
#   ~/.local/share/applications/rigelcut.desktop           app-menu entry
#   ~/.local/share/icons/hicolor/scalable/apps/rigelcut.svg
#   ~/.config/inkscape/extensions/rigelcut/                Inkscape "Send to RigelCut"
#     (also into Snap / Flatpak Inkscape's extension folders when present)
#   ~/.local/share/rigelcut/uninstall.sh                   uninstaller
set -euo pipefail

SRC="$(cd "$(dirname "$0")" && pwd)"
BIN_DIR="$HOME/.local/bin"
APP_DIR="$HOME/.local/share/applications"
ICON_DIR="$HOME/.local/share/icons/hicolor/scalable/apps"
EXT_ROOT="$HOME/.config/inkscape/extensions"
EXT_DIR="$EXT_ROOT/rigelcut"
CONF_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/rigelcut"
DATA_DIR="$HOME/.local/share/rigelcut"
# Inkscape from Snap / Flatpak keeps its extensions inside its sandbox folder
SNAP_EXT_ROOT="$HOME/snap/inkscape/current/.config/inkscape/extensions"
FLATPAK_EXT_ROOT="$HOME/.var/app/org.inkscape.Inkscape/config/inkscape/extensions"
PREBUILT="$SRC/bin/rigelcut"   # present in a release bundle

YES=0; UNINSTALL=0; PURGE=0
# the copy kept as ~/.local/share/rigelcut/uninstall.sh uninstalls by default
[ "$(basename "$0")" = uninstall.sh ] && UNINSTALL=1
for a in "$@"; do
  case "$a" in
    -y|--yes) YES=1 ;;
    --uninstall) UNINSTALL=1 ;;
    --purge) PURGE=1 ;;
    -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
    *) echo "unknown option: $a" >&2; exit 2 ;;
  esac
done

bold() { printf '\033[1m%s\033[0m\n' "$*"; }
ok()   { printf '  \033[32m✔\033[0m %s\n' "$*"; }
warn() { printf '  \033[33m!\033[0m %s\n' "$*"; }
die()  { printf '  \033[31m✘\033[0m %s\n' "$*" >&2; exit 1; }
ask() { # ask "question" -> 0 for yes
  [ "$YES" = 1 ] && return 0
  case "${RIGELCUT_INSTALL_DIALOG:-}" in
    zenity) zenity --question --title="RigelCut Setup — USB access" --no-markup --text="$1" --ok-label="Enable USB access" --cancel-label="Skip"; return ;;
    kdialog) kdialog --title "RigelCut Setup — USB access" --yes-label "Enable USB access" --no-label Skip --yesno "$1"; return ;;
  esac
  [ -t 0 ] || return 1
  read -r -p "  $1 [y/N] " r; [[ "$r" =~ ^[Yy] ]]
}

enable_usb_access() {
  if [ -z "${RIGELCUT_INSTALL_DIALOG:-}" ]; then
    sudo usermod -aG "$grp" "$USER"
  elif ! sudo -n usermod -aG "$grp" "$USER" 2>/dev/null; then
    command -v pkexec >/dev/null && pkexec --disable-internal-agent /usr/sbin/usermod -aG "$grp" "$USER"
  fi
}

# The per-user hicolor folder has no index.theme, so -t is needed or the cache
# isn't rebuilt, and a stale cache from another app hides the RigelCut icon.
refresh_icon_cache() {
  command -v gtk-update-icon-cache >/dev/null || return 0
  gtk-update-icon-cache -f -t -q "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
}

if [ "$UNINSTALL" = 1 ]; then
  bold "Uninstalling RigelCut"
  rm -f "$BIN_DIR/rigelcut" "$APP_DIR/rigelcut.desktop" "$ICON_DIR/rigelcut.svg"
  rm -rf "$EXT_DIR" "$SNAP_EXT_ROOT/rigelcut" "$FLATPAK_EXT_ROOT/rigelcut"
  rm -rf "$DATA_DIR"
  ok "removed program, menu entry, icon and Inkscape extension"
  if [ "$PURGE" = 1 ]; then
    rm -rf "$CONF_DIR"
    ok "removed settings ($CONF_DIR)"
  else
    ok "kept settings in $CONF_DIR (use --purge to delete)"
  fi
  command -v update-desktop-database >/dev/null && update-desktop-database "$APP_DIR" 2>/dev/null || true
  refresh_icon_cache
  exit 0
fi

[ "$(uname -s)" = Linux ] || die "this installer is for Linux"

if [ -x "$PREBUILT" ]; then
  bold "1/6  Checking this computer"
  [ "$(uname -m)" = x86_64 ] || die "this RigelCut build is for 64-bit PCs (x86_64); this computer is $(uname -m)"
  # glibc too old / libudev missing show up as unresolved libraries
  probs=$(ldd "$PREBUILT" 2>&1 | grep -E 'not found' || true)
  if [ -n "$probs" ]; then
    echo "$probs" | sed 's/^/    /' >&2
    if echo "$probs" | grep -q GLIBC_; then
      die "your Linux is too old for this build (needs glibc $(echo "$probs" | grep -o 'GLIBC_[0-9.]*' | sort -V | tail -1 | cut -d_ -f2)+, you have $(ldd --version | head -1 | awk '{print $NF}')). Update Linux, or build from source."
    fi
    die "missing system libraries (above). On Debian/Ubuntu: sudo apt install libudev1"
  fi
  ok "$(uname -m), system libraries OK"
  bold "2/6  Using the prebuilt program"
  BIN="$PREBUILT"
  ok "RigelCut $(cat "$SRC/VERSION" 2>/dev/null || echo)"
else
  MIN_RUST=1.96.0
  rust_version() { ( cd "$SRC" && "${RUSTC:-rustc}" --version | awk '$1 == "rustc" {print $2}' ); }
  rust_version_supported() {
    local major minor patch min_major min_minor min_patch
    [[ "$1" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)(-[[:alnum:].-]+)?$ ]] || return 1
    major=${BASH_REMATCH[1]} minor=${BASH_REMATCH[2]} patch=${BASH_REMATCH[3]}
    IFS=. read -r min_major min_minor min_patch <<< "$MIN_RUST"
    if (( 10#$major != 10#$min_major )); then
      (( 10#$major > 10#$min_major ))
    elif (( 10#$minor != 10#$min_minor )); then
      (( 10#$minor > 10#$min_minor ))
    elif (( 10#$patch != 10#$min_patch )); then
      (( 10#$patch > 10#$min_patch ))
    else
      [[ -z "${BASH_REMATCH[4]}" ]]
    fi
  }

  bold "1/6  Checking build tools"
  PM=""
  for m in apt-get dnf pacman zypper; do command -v $m >/dev/null && { PM=$m; break; }; done
  missing=()
  command -v cc >/dev/null || command -v gcc >/dev/null || missing+=(compiler)
  command -v pkg-config >/dev/null || missing+=(pkg-config)
  pkg-config --exists libudev 2>/dev/null || missing+=(libudev)
  if [ ${#missing[@]} -gt 0 ]; then
    case "$PM" in
      apt-get) cmd="sudo apt-get install -y build-essential pkg-config libudev-dev" ;;
      dnf)     cmd="sudo dnf install -y gcc pkgconf-pkg-config systemd-devel" ;;
      pacman)  cmd="sudo pacman -S --needed base-devel pkgconf systemd-libs" ;;
      zypper)  cmd="sudo zypper install -y gcc pkg-config libudev-devel" ;;
      *)       cmd="" ;;
    esac
    warn "missing: ${missing[*]}"
    if [ -n "$cmd" ] && ask "Install them now with: $cmd ?"; then
      $cmd
    else
      die "install them (${cmd:-C compiler, pkg-config, libudev development files}) and run ./install.sh again"
    fi
  fi
  ok "compiler, pkg-config and libudev found"

  if ! command -v cargo >/dev/null; then
    [ -x "$HOME/.cargo/bin/cargo" ] && export PATH="$HOME/.cargo/bin:$PATH"
  fi
  if ! command -v cargo >/dev/null; then
    warn "Rust (cargo) is not installed"
    if ask "Install Rust with rustup (https://rustup.rs, no root needed)?"; then
      curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
      export PATH="$HOME/.cargo/bin:$PATH"
    else
      die "install Rust from https://rustup.rs and run ./install.sh again"
    fi
  fi
  if [ -n "${RUSTC:-}" ] && ! ( cd "$SRC" && command -v -- "$RUSTC" >/dev/null ); then
    die "configured Rust compiler '$RUSTC' was not found or is not executable"
  fi
  RUSTV=$(rust_version) || die "could not determine the active Rust version (requires $MIN_RUST or newer)"
  if ! rust_version_supported "$RUSTV"; then
    warn "Rust ${RUSTV:-version unknown} does not meet the $MIN_RUST minimum"
    if command -v rustup >/dev/null && ask "Update Rust with 'rustup update stable'?"; then
      rustup update stable
      RUSTV=$(rust_version) || die "could not determine the active Rust version after update"
      rust_version_supported "$RUSTV" ||
        die "Rust $MIN_RUST or newer is required; the active version in $SRC is still ${RUSTV:-unknown}"
    else
      die "Rust $MIN_RUST or newer is required"
    fi
  fi
  ok "Rust $RUSTV"

  bold "2/6  Building (first build takes a few minutes)"
  ( cd "$SRC" && cargo build --release --locked 2>&1 | grep -E '^(error|warning: unused)|Finished' || true )
  [ -x "$SRC/target/release/rigelcut" ] || die "build failed – run 'cargo build --release' in $SRC to see why"
  ok "built target/release/rigelcut"
  BIN="$SRC/target/release/rigelcut"
fi

if ! "$BIN" --check-file-picker >/dev/null 2>&1; then
  warn "No file picker. Install zenity or xdg-desktop-portal with a backend such as xdg-desktop-portal-gtk."
fi

bold "3/6  Installing the program"
mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"
install -m 755 "$BIN" "$BIN_DIR/rigelcut"
install -m 644 "$SRC/assets/rigelcut.svg" "$ICON_DIR/rigelcut.svg"
# Escape the executable for both the desktop entry string and the quoted Exec argument.
desktop_exec="$BIN_DIR/rigelcut"
desktop_exec=${desktop_exec//\\/\\\\\\\\}
desktop_exec=${desktop_exec//\"/\\\\\"}
desktop_exec=${desktop_exec//\`/\\\\\`}
desktop_exec=${desktop_exec//\$/\\\\\$}
desktop_exec=${desktop_exec//%/%%}
cat > "$APP_DIR/rigelcut.desktop" <<DESK
[Desktop Entry]
Type=Application
Name=RigelCut
GenericName=Laser Cutter Control
Comment=Laser engraving software compatible with FluidNC and GRBL
Exec="$desktop_exec" %U
Icon=rigelcut
Terminal=false
Categories=Graphics;Engineering;
MimeType=image/svg+xml;image/vnd.dxf;image/png;image/jpeg;x-scheme-handler/rigelcut;
StartupWMClass=rigelcut
Keywords=laser;cnc;fluidnc;grbl;engrave;cut;
DESK
command -v update-desktop-database >/dev/null && update-desktop-database "$APP_DIR" 2>/dev/null || true
# rigelcut:// links open RigelCut (used by Snap/Flatpak Inkscape, which can't start it directly)
command -v xdg-mime >/dev/null && xdg-mime default rigelcut.desktop x-scheme-handler/rigelcut 2>/dev/null || true
refresh_icon_cache
ok "$BIN_DIR/rigelcut"
ok "app menu entry \"RigelCut\""
mkdir -p "$DATA_DIR"
install -m 755 "$SRC/install.sh" "$DATA_DIR/uninstall.sh"
install -m 644 "$SRC/README.md" "$SRC/CONTRIBUTING.md" "$SRC/CLA.md" "$DATA_DIR/"
install -Dm 644 "$SRC/docs/README.md" "$DATA_DIR/docs/README.md"
install -Dm 644 -t "$DATA_DIR/docs/screenshots" "$SRC/docs/screenshots/"{workspace,toolpath-preview}.png
install -Dm 644 "$SRC/assets/rigelcut.svg" "$DATA_DIR/assets/rigelcut.svg"
install -m 644 "$SRC/LICENSE" "$SRC/LICENSING.md" "$SRC/THIRD_PARTY_NOTICES.md" "$DATA_DIR/"
case ":$PATH:" in *":$BIN_DIR:"*) ;; *) warn "$BIN_DIR is not on your PATH – add it to use 'rigelcut' in a terminal (the app menu works anyway)";; esac
bold "4/6  Inkscape integration"
put_ext() { # put_ext EXTENSIONS_ROOT LABEL
  mkdir -p "$1/rigelcut"
  install -m 644 "$SRC/inkscape/rigelcut_send.inx" "$1/rigelcut/"
  install -m 755 "$SRC/inkscape/rigelcut_send.py" "$1/rigelcut/"
  ok "$2: Extensions → Laser → Send to RigelCut (restart Inkscape to see it)"
}
found_ink=0
if command -v inkscape >/dev/null && ! readlink -f "$(command -v inkscape)" | grep -q '^/snap/'; then
  found_ink=1; put_ext "$EXT_ROOT" "Inkscape"
elif [ -d "$HOME/.config/inkscape" ]; then
  found_ink=1; put_ext "$EXT_ROOT" "Inkscape"
fi
if command -v flatpak >/dev/null && flatpak info org.inkscape.Inkscape >/dev/null 2>&1; then
  found_ink=1; put_ext "$FLATPAK_EXT_ROOT" "Inkscape (Flatpak)"
fi
if [ -d /snap/inkscape ] || { command -v snap >/dev/null && snap list inkscape >/dev/null 2>&1; }; then
  found_ink=1
  if [ -d "$HOME/snap/inkscape/current" ]; then
    put_ext "$SNAP_EXT_ROOT" "Inkscape (Snap)"
  else
    warn "Inkscape (Snap) has never been started: open Inkscape once, close it, then run this installer again"
  fi
fi
if [ "$found_ink" = 0 ]; then
  warn "Inkscape not found – skipped (install Inkscape, start it once, then run this installer again)"
fi

bold "5/6  USB serial permission"
USER="${USER:-$(id -un)}"
grp=dialout; getent group uucp >/dev/null && ! getent group dialout >/dev/null && grp=uucp
if id -nG "$USER" | tr ' ' '\n' | grep -qx "$grp"; then
  ok "you are in the '$grp' group (USB serial access)"
elif ask "Add $USER to the '$grp' group so RigelCut can open /dev/ttyUSB*? (needs sudo; log out and back in afterwards)"; then
  if enable_usb_access; then
    warn "added – log out and back in (or reboot) before connecting over USB"
  else
    warn "USB access was not enabled. WiFi still works. To enable USB, run: sudo usermod -aG $grp $USER"
  fi
else
  warn "not in '$grp': USB connections will fail with 'Permission denied' (WiFi still works). Fix: sudo usermod -aG $grp $USER"
fi

bold "6/6  Done"
echo "  Start RigelCut from the app menu, or run: rigelcut"
echo "  Setup guide: $DATA_DIR/README.md"
echo "  To uninstall: $DATA_DIR/uninstall.sh"
