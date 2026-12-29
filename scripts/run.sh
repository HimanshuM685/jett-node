#!/usr/bin/env bash
# Run a node without Docker: reads .env, builds, downloads the models, starts llama-server and the node.
# Set JETT_LOCAL to use your own model server instead. Ctrl-C stops everything this script started.
set -euo pipefail
cd "$(dirname "$0")/.."

# Variables already set win over .env, as with Docker Compose.
if [ -f .env ]; then
  given="$(export -p | grep -E '^declare -x (JETT|LLAMA)_[A-Z_]+=' || true)"
  set -a; . ./.env; set +a
  eval "$given"
fi
# Check everything before the long build and download.
for v in JETT_COORDINATOR JETT_NODE_TOKEN; do
  [ -n "${!v:-}" ] || { echo "$v is not set: cp .env.example .env and fill it in" >&2; exit 1; }
done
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
  # curl exits with 7 when nothing is listening
  busy=0; curl -s -o /dev/null --max-time 3 "$JETT_LOCAL" || busy=$?
  [ "$busy" = 7 ] || { echo "port $LLAMA_PORT is in use: set LLAMA_PORT to a free one, or JETT_LOCAL=$JETT_LOCAL if that is your model server" >&2; exit 1; }
  cargo build --release --locked
  ./scripts/fetch-models.sh
  ./scripts/llama.sh & PIDS+=($!)
  until curl -sf -o /dev/null "$JETT_LOCAL/v1/models"; do
    kill -0 "${PIDS[0]}" 2>/dev/null || { echo "llama-server did not start, see above" >&2; exit 1; }
    sleep 1
  done
else
  cargo build --release --locked
fi

./target/release/jett-node & PIDS+=($!)
# If either one stops, stop the other: a node without its model server would fail every job.
while :; do
  for p in "${PIDS[@]}"; do
    kill -0 "$p" 2>/dev/null || { echo "a process stopped, shutting down" >&2; exit 1; }
  done
  sleep 1
done
