#!/usr/bin/env bash
# Run a node without Docker: reads .env, builds, downloads the models, starts llama-server and the node.
# Set JETT_LOCAL to use your own model server instead. Ctrl-C stops everything this script started.
set -euo pipefail
cd "$(dirname "$0")/.."

# Read .env as Docker Compose does: plain KEY=VALUE lines, not shell code. Variables already set win.
if [ -f .env ]; then
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line%$'\r'}"
    [[ $line =~ ^[[:space:]]*([A-Za-z_][A-Za-z0-9_]*)=[[:space:]]*(.*)$ ]] || continue
    key="${BASH_REMATCH[1]}" value="${BASH_REMATCH[2]}"
    case "$value" in
      \"*) value="${value#?}"; value="${value%%\"*}" ;;
      \'*) value="${value#?}"; value="${value%%\'*}" ;;
      *) value="${value%%[[:space:]]#*}"; value="${value%"${value##*[![:space:]]}"}" ;;
    esac
    [ -n "${!key+set}" ] || export "$key=$value"
  done < .env
fi
# Check everything before the long build and download.
for v in JETT_COORDINATOR JETT_NODE_TOKEN; do
  [ -n "${!v:-}" ] || { echo "$v is not set: cp .env.example .env and fill it in" >&2; exit 1; }
done
export -n JETT_NODE_TOKEN # only the node gets it, not the build or llama-server
need() { command -v "$1" >/dev/null || { echo "$1 not found: $2" >&2; exit 1; }; }
need cargo "install Rust from https://rustup.rs"

PIDS=()
trap 'for p in ${PIDS[@]+"${PIDS[@]}"}; do kill "$p" 2>/dev/null || true; done' EXIT
trap 'exit 130' INT TERM

if [ -z "${JETT_LOCAL:-}" ]; then
  need llama-server "install llama.cpp from https://github.com/ggml-org/llama.cpp (macOS: brew install llama.cpp)"
  need python3 "scripts/fetch-models.sh uses it"
  export LLAMA_HOST=127.0.0.1 LLAMA_PORT="${LLAMA_PORT:-8080}"
  export JETT_LOCAL="http://127.0.0.1:$LLAMA_PORT"
  # An HTTP proxy can't reach this machine's 127.0.0.1; applies to curl below and to the node.
  bypass="${NO_PROXY:-${no_proxy:-}}"
  export NO_PROXY="127.0.0.1${bypass:+,$bypass}"; export no_proxy="$NO_PROXY"
  # curl exits with 7 when nothing is listening
  busy=0; curl -s -o /dev/null --max-time 3 "$JETT_LOCAL" || busy=$?
  [ "$busy" = 7 ] || { echo "port $LLAMA_PORT is in use: set LLAMA_PORT to a free one, or JETT_LOCAL=$JETT_LOCAL if that is your model server" >&2; exit 1; }
  cargo build --release --locked
  ./scripts/fetch-models.sh
  # With LLAMA_API_KEY set, llama-server would refuse the node's requests.
  env -u LLAMA_API_KEY ./scripts/llama.sh & PIDS+=($!)
  tries=0
  until curl -sf -o /dev/null --max-time 3 "$JETT_LOCAL/v1/models"; do
    kill -0 "${PIDS[0]}" 2>/dev/null || { echo "llama-server did not start, see above" >&2; exit 1; }
    [ $((tries += 1)) -lt 120 ] || { echo "llama-server is running but does not answer $JETT_LOCAL/v1/models, see above" >&2; exit 1; }
    sleep 1
  done
else
  cargo build --release --locked
fi

JETT_NODE_TOKEN="$JETT_NODE_TOKEN" cargo run --release --locked & PIDS+=($!)
# If either one stops, stop the other: a node without its model server would fail every job.
while :; do
  for p in "${PIDS[@]}"; do
    kill -0 "$p" 2>/dev/null || { echo "a process stopped, shutting down" >&2; exit 1; }
  done
  sleep 1
done
