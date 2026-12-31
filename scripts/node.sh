#!/bin/sh
# Starts the node in its container, and not as root: as whoever owns ./models, so that it can write there.
set -eu
read -r _ host _ </proc/self/uid_map # who root in here is outside. Not 0 in rootless Docker: harmless
if [ "$(id -u)" = 0 ] && [ "$host" = 0 ]; then
  owner="$(stat -c %u:%g models)"
  case "$owner" in 0:*) owner=10001:10001 ;; esac # Docker made the folder
  chown -Rh --from=0 "$owner" models              # and older versions of this made files in it as root
  exec setpriv --reuid "${owner%:*}" --regid "${owner#*:}" --clear-groups jett-node
fi
exec jett-node
