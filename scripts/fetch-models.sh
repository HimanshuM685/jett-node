#!/usr/bin/env bash
# Download the models in models.json into models/ and check their SHA-256. Skips what is there.
# JETT_MODELS picks some of them. docker-compose.yml runs this before the model server starts.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p models

sha() { { sha256sum "$1" 2>/dev/null || shasum -a 256 "$1"; } | cut -d' ' -f1; }
fetch() { # url sha256 file
  if [ -f "$3" ]; then
    [ "$(sha "$3")" = "$2" ] || { echo "$3 does not match models.json; delete it and run again" >&2; return 1; }
    return
  fi
  echo "downloading $3 (about 1 GB, the first time only)"
  local job=
  trap 'kill $job 2>/dev/null; exit 1' TERM
  curl -fSL --silent --show-error --retry 3 -C - -o "$3.part" "$1" & job=$!
  wait "$job"
  [ "$(sha "$3.part")" = "$2" ] || { rm -f "$3.part"; echo "$3: wrong SHA-256, download removed" >&2; return 1; }
  mv "$3.part" "$3"
}

only="${JETT_MODELS:-}"
list="$(jq -r --arg only "${only// /}" '
  ($only | split(",")) as $only | (map(.id)) as $all
  | (($only - $all) | if length > 0 then error("JETT_MODELS names \(join(", ")), but models.json has only \($all | join(", "))") else empty end),
    (.[] | select($only == [] or (.id | IN($only[]))) | [.gguf.url, .gguf.sha256, "models/\(.id).gguf"] | @tsv)
' models.json)"

# Background jobs ignore Ctrl-C, so stop them here.
PIDS=()
trap 'kill ${PIDS[@]+"${PIDS[@]}"} 2>/dev/null || true' EXIT
trap 'exit 130' INT TERM
while IFS=$'\t' read -r url sum file; do
  fetch "$url" "$sum" "$file" & PIDS+=($!)
done <<< "$list"
bad=0; for p in "${PIDS[@]}"; do wait "$p" || bad=1; done
[ "$bad" = 1 ] || echo "models ready"
exit $bad
