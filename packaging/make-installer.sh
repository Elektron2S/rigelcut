#!/usr/bin/env bash
# Build a standalone RigelCut installer: one file the user downloads and runs,
# with no Rust, compiler or source code needed on their computer.
#
#   packaging/make-installer.sh          → dist/RigelCut-<version>-linux-<arch>.run
#
# The user then runs:   sh RigelCut-<version>-linux-x86_64.run   (add -y to answer yes to everything)
#
# Linux programs only run on a glibc at least as new as the one they were
# linked against. So the release is built with cargo-zigbuild against an old
# glibc (default 2.28: Ubuntu 20.04, Debian 10, RHEL 8 and newer), whatever
# this computer runs. glibc is only linked dynamically from the user's system,
# never shipped. Setup, once:
#   cargo install --locked cargo-zigbuild      plus zig on PATH (https://ziglang.org,
#                                               or the "ziglang" PyPI package)
#   GLIBC=2.31 packaging/make-installer.sh     pick another minimum glibc
#   NO_ZIG=1 packaging/make-installer.sh       plain cargo build (needs this machine's glibc)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=$(uname -m)
NAME="RigelCut-$VERSION-linux-$ARCH"
DIST="$ROOT/dist"

GLIBC="${GLIBC:-2.28}"
if [ -z "${NO_ZIG:-}" ] && cargo zigbuild --help >/dev/null 2>&1 && command -v zig >/dev/null; then
  echo "Building RigelCut $VERSION (release, for glibc $GLIBC and newer)…"
  # same-arch "cross" build: the host's libudev is fine to link against
  PKG_CONFIG_ALLOW_CROSS=1 cargo zigbuild --release --locked --target "x86_64-unknown-linux-gnu.$GLIBC"
  BUILT=target/x86_64-unknown-linux-gnu/release/rigelcut
else
  echo "warning: cargo-zigbuild or zig not found (or NO_ZIG set): building against this computer's glibc," >&2
  echo "         so the installer won't run on older Linux. See the top of this script." >&2
  echo "Building RigelCut $VERSION (release)…"
  cargo build --release --locked
  BUILT=target/release/rigelcut
fi

STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT
B="$STAGE/rigelcut"
mkdir -p "$B/bin" "$B/assets" "$B/docs/screenshots" "$B/inkscape"
install -m 755 "$BUILT" "$B/bin/rigelcut"
strip "$B/bin/rigelcut" 2>/dev/null || true
install -m 644 assets/rigelcut.svg "$B/assets/"
install -m 644 inkscape/rigelcut_send.inx "$B/inkscape/"
install -m 755 inkscape/rigelcut_send.py "$B/inkscape/"
install -m 755 install.sh "$B/install.sh"
install -m 755 packaging/install-wizard.sh "$B/install-wizard.sh"
install -m 644 README.md CONTRIBUTING.md CLA.md "$B/"
install -m 644 docs/README.md "$B/docs/"
install -m 644 docs/screenshots/{workspace,toolpath-preview}.png "$B/docs/screenshots/"
install -m 644 LICENSE LICENSING.md THIRD_PARTY_NOTICES.md "$B/"
echo "$VERSION" > "$B/VERSION"

mkdir -p "$DIST"

RUN="$DIST/$NAME.run"
cat > "$RUN" <<STUB
#!/bin/sh
# RigelCut $VERSION installer for Linux ($ARCH).
#
#   sh $NAME.run                 install (asks before anything that needs sudo)
#   sh $NAME.run --terminal      use the terminal wizard
#   sh $NAME.run -y              install, answer yes to every question
#   sh $NAME.run --uninstall     remove RigelCut (keeps your settings)
#
# This file is a shell script followed by a .tar.gz of the program.
STUB
cat >> "$RUN" <<'STUB'
set -e
wizard=
if [ "$#" = 1 ] && [ "$1" = --terminal ]; then
  wizard=terminal
elif [ "$#" = 0 ]; then
  if [ -n "$DISPLAY" ] || [ -n "$WAYLAND_DISPLAY" ]; then
    wizard=terminal
    if command -v zenity >/dev/null; then wizard=zenity
    elif command -v kdialog >/dev/null; then wizard=kdialog
    fi
  elif [ -t 0 ]; then
    wizard=terminal
  fi
fi
# If launched from a file manager without a dialog tool, open a terminal.
if [ "$wizard" = terminal ] && [ ! -t 0 ] && [ -z "$RIGELCUT_IN_TERM" ] && { [ -n "$DISPLAY" ] || [ -n "$WAYLAND_DISPLAY" ]; }; then
  export RIGELCUT_IN_TERM=1
  self=$(readlink -f "$0")
  launch='sh "$0" "$@" || { rc=$?; printf "\nPress Enter to close. "; read -r x; exit "$rc"; }'
  for t in x-terminal-emulator gnome-terminal konsole xfce4-terminal xterm; do
    command -v "$t" >/dev/null || continue
    case "$t" in
      gnome-terminal) exec gnome-terminal --wait -- sh -c "$launch" "$self" "$@" ;;
      *) exec "$t" -e sh -c "$launch" "$self" "$@" ;;
    esac
  done
fi
command -v bash >/dev/null || { echo "bash is required" >&2; exit 1; }
T=$(mktemp -d "${TMPDIR:-/tmp}/rigelcut-install.XXXXXX")
trap 'rm -rf "$T"' EXIT
trap 'exit 130' INT TERM
line=$(awk '/^__RIGELCUT_ARCHIVE__$/ { print NR + 1; exit }' "$0")
tail -n +"$line" "$0" | tar -xzf - -C "$T" || { echo "The installer file is damaged; download it again." >&2; exit 1; }
rc=0
if [ -n "$wizard" ]; then
  bash "$T/rigelcut/install-wizard.sh" "$wizard" || rc=$?
else
  bash "$T/rigelcut/install.sh" "$@" || rc=$?
fi
exit $rc
__RIGELCUT_ARCHIVE__
STUB
tar -C "$STAGE" -czf - --owner=0 --group=0 rigelcut >> "$RUN"
chmod 755 "$RUN"

need=$(objdump -T "$B/bin/rigelcut" 2>/dev/null | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1 | cut -d_ -f2 || true)
echo
echo "Done:"
ls -lh "$RUN" | awk '{print "  " $5 "\t" $9}'
echo "  needs glibc ${need:-?} or newer on the user's computer"
