#!/bin/sh
# Makes the small system that the commands of the builder of a droid's own apps find in their sandbox: BusyBox, apptest
# and the libraries that apptest needs, and nothing else.
#   builder-root.sh FOLDER BUSYBOX APPTEST
# BUSYBOX is the statically linked program (Debian's busybox-static), APPTEST `cargo build --release -p droid-own`.
set -eu
root=$1 busybox=$2 apptest=$3
for folder in bin etc dev lib lib64 proc root run sys tmp usr var work; do mkdir -p "$root/$folder"; done
install -m 0755 "$busybox" "$root/bin/busybox"
for name in $("$busybox" --list); do [ "$name" = busybox ] || ln -s busybox "$root/bin/$name"; done
install -m 0755 "$apptest" "$root/bin/apptest"
# Where the program looks for them: the loader by its path, the rest by name.
ldd "$apptest" | sed -nE 's/.*(=> |^[[:space:]]*)(\/[^ ]+) \(.*/\2/p' | while read -r library; do
  mkdir -p "$root$(dirname "$library")"
  cp -L "$library" "$root$library"
done
chroot "$root" /bin/apptest 2>&1 | grep -q '^apptest app.js'
