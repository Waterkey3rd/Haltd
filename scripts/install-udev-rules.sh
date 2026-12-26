#!/usr/bin/env bash
# Install or uninstall Haltd's canonical Linux udev rules (packaging/udev/69-haltd.rules).
# Prefer `sudo haltd probe udev install` when the haltd binary is already installed.
#
# Usage:
#   scripts/install-udev-rules.sh [--print | --uninstall] [--no-reload]

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RULES_SRC="$ROOT/packaging/udev/69-haltd.rules"
RULES_DEST="/etc/udev/rules.d/69-haltd.rules"

ACTION="install"
RELOAD=1

while (($# > 0)); do
  case "$1" in
    --print)
      ACTION="print"
      ;;
    --uninstall)
      ACTION="uninstall"
      ;;
    --no-reload)
      RELOAD=0
      ;;
    -h|--help)
      sed -n '2,7p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
  shift
done

if [[ ! -f "$RULES_SRC" ]]; then
  echo "Missing canonical rules file: $RULES_SRC" >&2
  exit 1
fi

if [[ "$ACTION" == "print" ]]; then
  cat "$RULES_SRC"
  exit 0
fi

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "udev rules are only applicable on Linux." >&2
  exit 1
fi

if [[ "$EUID" -ne 0 ]]; then
  echo "Root privileges are required to modify $RULES_DEST." >&2
  echo "Run: sudo $0 $*" >&2
  exit 1
fi

if [[ "$ACTION" == "uninstall" ]]; then
  if [[ -f "$RULES_DEST" ]]; then
    if ! grep -q '^# managed-by: haltd$' "$RULES_DEST"; then
      echo "Refusing to remove $RULES_DEST: missing '# managed-by: haltd' marker." >&2
      exit 1
    fi
    rm -f "$RULES_DEST"
    echo "Removed $RULES_DEST"
  else
    echo "$RULES_DEST is not installed."
  fi
else
  install -D -m 0644 "$RULES_SRC" "$RULES_DEST"
  echo "Installed $RULES_DEST"
fi

if ((RELOAD == 1)); then
  if command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload-rules
    udevadm trigger --subsystem-match=usb --subsystem-match=tty
    echo "Reloaded udev rules. Reconnect your probe if permissions do not update immediately."
  else
    echo "warning: udevadm not found; reload udev manually or reboot." >&2
  fi
fi
