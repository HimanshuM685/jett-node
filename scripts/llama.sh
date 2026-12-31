#!/usr/bin/env bash
# Serves the models listed in models/models.ini with llama-server. The node (src/models.rs) writes that
# file and tells llama-server when it changes. start.sh or docker-compose.yml runs this.
set -euo pipefail
cd "$(dirname "$0")/.."
until [ -f models/models.ini ]; do sleep 1; done # the node makes it when it first starts

# Keep websites open in a browser on this machine from using the server.
export LLAMA_ARG_CORS_ORIGINS="${LLAMA_ARG_CORS_ORIGINS:-localhost}"
# --reasoning off: Jett drops text a model writes to itself, so nobody should wait for it.
# --cache-type: conversations take half the memory. --cache-ram: and few of them are kept besides.
# --ubatch-size: long prompts are read about twice as fast as with the usual 512.
# --models-memory-margin: picked models that don't fit in a graphics chip's memory together take turns.
# --models-max: it doesn't look at the computer's own memory, so on the processor it's one at a time.
exec llama-server --models-preset models/models.ini --models-max "${JETT_MODELS_MAX:-1}" --models-memory-margin 1024 --no-ui \
  --host "${LLAMA_HOST:-127.0.0.1}" --port "${LLAMA_PORT:-8417}" --parallel "${JETT_CAPACITY:-1}" \
  --reasoning off --ubatch-size 2048 --cache-type-k q8_0 --cache-type-v q8_0 --cache-ram 1024
