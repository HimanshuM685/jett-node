#!/usr/bin/env bash
# Download every model in models.json into models/ and check its SHA-256. Skips what is there.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p models

sha() { { sha256sum "$1" 2>/dev/null || shasum -a 256 "$1"; } | cut -d' ' -f1; }
fetch() { # url sha256 file
  if [ -f "$3" ]; then
    [ "$(sha "$3")" = "$2" ] || { echo "$3 does not match models.json; delete it and run again" >&2; return 1; }
    return
  fi
  echo "downloading $3"
  local job=
  trap 'kill $job 2>/dev/null; exit 1' TERM
  curl -fSL --silent --show-error --retry 3 -C - -o "$3.part" "$1" & job=$!
  wait "$job"
  [ "$(sha "$3.part")" = "$2" ] || { rm -f "$3.part"; echo "$3: wrong SHA-256, download removed" >&2; return 1; }
  mv "$3.part" "$3"
}

# Background jobs ignore Ctrl-C, so stop them here.
PIDS=()
trap 'kill ${PIDS[@]+"${PIDS[@]}"} 2>/dev/null || true' EXIT
trap 'exit 130' INT TERM
while IFS=$'\t' read -r url sum file; do
  fetch "$url" "$sum" "$file" & PIDS+=($!)
done < <(python3 -c '
import json
for m in json.load(open("models.json")):
    print(m["gguf"]["url"], m["gguf"]["sha256"], "models/%s.gguf" % m["id"], sep="\t")
')
bad=0; for p in "${PIDS[@]}"; do wait "$p" || bad=1; done
exit $bad
