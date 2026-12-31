#!/bin/sh
# Removes the Port OS package (a macOS package has no uninstaller of its
# own). Stops the LaunchDaemon and deletes the installed files. Keeps
# /Library/Application Support/PortOS (configuration, plugins, the cloud
# link) unless --purge, which also deletes the logs and the _portos user.
# Run `sudo -u _portos portos --home "/Library/Application Support/PortOS"
# cloud unlink` first to revoke the link at Port OS Cloud.
#
#   sudo /usr/local/lib/portos/uninstall.sh [--purge]
set -e

LABEL=com.portoperatingsystem.portos.daemon
IDENTIFIER=com.portoperatingsystem.portos
HOME_DIR="/Library/Application Support/PortOS"
LOG_DIR=/Library/Logs/PortOS
NAME=_portos

purge=0
case "${1:-}" in
    "") ;;
    --purge) purge=1 ;;
    *)
        echo "usage: sudo $0 [--purge]" >&2
        exit 2
        ;;
esac
if [ "$(id -u)" != 0 ]; then
    echo "uninstall: run with sudo" >&2
    exit 1
fi

launchctl bootout "system/$LABEL" >/dev/null 2>&1 || true
rm -f "/Library/LaunchDaemons/$LABEL.plist" /usr/local/bin/portos /usr/local/bin/portos-tray /usr/local/bin/wifedive /usr/local/bin/portos-mac-backend
rm -rf /usr/local/lib/portos /usr/local/share/doc/portos
pkgutil --forget "$IDENTIFIER" >/dev/null 2>&1 || true

if [ "$purge" = 1 ]; then
    rm -rf "$HOME_DIR" "$LOG_DIR"
    dscl . -delete "/Users/$NAME" >/dev/null 2>&1 || true
    dscl . -delete "/Groups/$NAME" >/dev/null 2>&1 || true
    echo "uninstall: removed Port OS and its data"
else
    echo "uninstall: removed Port OS; kept $HOME_DIR (use --purge to delete it)"
fi
