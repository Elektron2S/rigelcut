#!/usr/bin/env bash
set -eu

cd "$(dirname "$0")"
version=$(<VERSION)
ui=$1

page() {
  local title=$1 body=$2 forward=$3 back=${4:-} status=0 choice
  local shortcut=${forward:0:1}
  case "$ui" in
    zenity)
      local extra=()
      [ -z "$back" ] || extra+=(--extra-button=Back)
      choice=$(zenity --question --title="$title" --width=480 --no-markup --text="$body" \
        --ok-label="$forward" --cancel-label=Cancel "${extra[@]}") || status=$?
      [ "$choice" != Back ] || return 1
      [ "$status" = 0 ] || return 2
      ;;
    kdialog)
      if [ -n "$back" ]; then
        kdialog --title "$title" --yes-label "$forward" --no-label Back --cancel-label Cancel --yesnocancel "$body" || return "$?"
      else
        kdialog --title "$title" --yes-label "$forward" --no-label Cancel --yesno "$body" || return 2
      fi
      ;;
    terminal)
      printf '\n%s\n%s\n' "$title" "$body"
      while true; do
        if [ -n "$back" ]; then
          printf '[%s] %s  [B] Back  [C] Cancel: ' "$shortcut" "$forward"
        else
          printf '[%s] %s  [C] Cancel: ' "$shortcut" "$forward"
        fi
        read -r choice || return 2
        case "${choice,,}" in
          "${shortcut,,}"|"${forward,,}") return 0 ;;
          b|back) [ -z "$back" ] || return 1 ;;
          c|cancel) return 2 ;;
        esac
      done
      ;;
  esac
}

while true; do
  page "RigelCut Setup — Welcome" "Welcome to RigelCut $version Setup.

This wizard installs RigelCut for your account. Choose Next to see what will be installed." Next || exit 0
  step=0
  page "RigelCut Setup — Ready to install" "Install RigelCut in $HOME/.local/bin and add it to your app menu.

Setup adds Send to RigelCut for any supported Inkscape installation it detects. You'll be asked separately about optional USB serial access if needed.

Choose Install to continue, or Back to return to the welcome page." Install back || step=$?
  case "$step" in
    0) break ;;
    1) ;;
    *) exit 0 ;;
  esac
done

if [ "$ui" = terminal ]; then
  bash ./install.sh
  printf '\nPress Enter to finish RigelCut Setup. '
  read -r _ || true
  exit 0
fi

log=$(mktemp)
trap 'rm -f "$log"' EXIT
status=0
RIGELCUT_INSTALL_DIALOG="$ui" bash ./install.sh > "$log" 2>&1 || status=$?
sed -i -E $'s/\033\\[[0-9;]*m//g' "$log"
if [ "$status" = 0 ]; then
  title="RigelCut Setup — Installation complete"
  notes=$(sed -n -E '/^  (✔ Inkscape|! )/s/^  //p' "$log")
  message="RigelCut is ready. Open it from your app menu."
  if [ -n "$notes" ]; then
    message="$message

$notes"
  fi
  case "$ui" in
    zenity) zenity --info --title="$title" --width=480 --no-markup --text="$message" --ok-label=Finish || true ;;
    kdialog) kdialog --title "$title" --ok-label Finish --msgbox "$message" || true ;;
  esac
else
  title="RigelCut Setup — Installation failed"
  case "$ui" in
    zenity) zenity --text-info --title="$title" --filename="$log" --width=640 --height=400 || true ;;
    kdialog) kdialog --title "$title" --ok-label Close --detailederror "RigelCut could not be installed." "$(<"$log")" || true ;;
  esac
fi
exit "$status"
