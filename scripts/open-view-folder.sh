#!/usr/bin/env bash
# Hyprland passes the stable window ID (hexadecimal) and PID captured on keypress.
set -eu
window=${1:-}
pid=${2:-}
tracr="$HOME/.cargo/bin/tracr"

# Preserve trailing newlines in directory names across command substitution.
if [[ -n $window ]] && result=$("$tracr" --once view-folder --window "$window" && printf .); then
    folder=${result%$'\n.'}
    if [[ -d $folder ]]; then
        exec setsid uwsm-app -- xdg-terminal-exec --dir="$folder" "$tracr" .
    fi
fi

exec omarchy-launch-terminal "--pid=$pid" "$tracr" .
