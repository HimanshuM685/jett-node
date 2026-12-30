#!/usr/bin/env bash
# Starts this computer as a Jett contributor. Run it again to update (after `git pull`), or after
# restarting the computer. `./start.sh stop` stops everything.
#
# If llama.cpp is installed, it runs the models, because it can use the graphics chip. If not, Docker
# brings its own copy, which uses the processor.
set -euo pipefail
cd "$(dirname "$0")"

export LLAMA_PORT="${LLAMA_PORT:-8417}"
PID=models/llama.pid LOG=models/llama.log
MIN_BUILD=10828 # the first llama.cpp that runs every model Jett offers

stop_llama() {
  [ -f "$PID" ] || return 0
  local pid; pid="$(cat "$PID")"
  rm -f "$PID"
  case "$(ps -p "$pid" -o command= 2>/dev/null)" in *llama-server*) ;; *) return 0 ;; esac
  local models; models="$(pgrep -P "$pid" || true)" # it runs each model in a process of its own
  kill "$pid" 2>/dev/null || true
  for _ in 1 2 3 4 5 6; do kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
  # shellcheck disable=SC2086
  kill -9 "$pid" $models 2>/dev/null || true # it was in the middle of a long answer
}

# Whether the installed llama.cpp can be used.
have_llama() {
  command -v llama-server >/dev/null || return 1
  local version build
  version="$(llama-server --version 2>&1 || true)"
  build="$(sed -nE 's/^version: ([0-9]+) .*/\1/p; s/^version: .*\(build ([0-9]+).*/\1/p' <<<"$version" | head -1)"
  [ "${build:-0}" -ge "$MIN_BUILD" ] && return 0
  echo "The installed llama.cpp is too old, so Docker brings its own. To use yours, update it and run this again."
  return 1
}

if [ "${1:-}" = stop ]; then
  docker compose down
  stop_llama
  exit
fi

[ -f .env ] || { echo "There's no .env here. The Jett site gives you one: Contributing, Add a computer." >&2; exit 1; }
docker info >/dev/null 2>&1 || { echo "Docker isn't running. Start it, then run this again." >&2; exit 1; }
mkdir -p models
stop_llama
export JETT_USER; JETT_USER="$(id -u):$(id -g)" # so that the files in models/ are yours

if have_llama; then
  # Its list of graphics chips has lines like "MTL0: Apple M5 (12124 MiB, 12123 MiB free)".
  memory="$(llama-server --list-devices 2>/dev/null | sed -nE 's/^ *[A-Za-z]+[0-9]+: .*\(([0-9]+) MiB.*/\1/p' | awk '{ s += $1 } END { print s + 0 }')"
  if [ "$memory" -gt 2048 ]; then
    export JETT_MEMORY_MB=$((memory - 1024)) JETT_CONTEXT=1000000000
    echo "Using the installed llama.cpp, with the graphics chip."
  else
    echo "Using the installed llama.cpp, on the processor."
  fi
  if [ "$(docker info --format '{{.OperatingSystem}}')" = "Docker Desktop" ] || [ "$(uname)" = Darwin ]; then
    export JETT_LOCAL="http://host.docker.internal:$LLAMA_PORT"
    node='{}'
  else
    export JETT_LOCAL="http://127.0.0.1:$LLAMA_PORT"
    node='{"network_mode": "host"}' # the only way to a server that listens on this computer only
  fi
  docker compose rm -sf llama >/dev/null 2>&1 || true # from before llama.cpp was installed
  JETT_CAPACITY="$(sed -n 's/^JETT_CAPACITY=//p' .env | tail -1)" nohup scripts/llama.sh >"$LOG" 2>&1 </dev/null &
  echo $! >"$PID"
  docker compose -f docker-compose.yml -f - up -d --build --no-deps node <<<"{\"services\": {\"node\": $node}}"
  kill -0 "$(cat "$PID")" 2>/dev/null || { echo "llama.cpp didn't start:" >&2; tail -5 "$LOG" >&2; exit 1; }
else
  docker compose pull -q llama || true # an older copy may not know the newest models
  docker compose up -d --build
fi

echo "Started. Pick models and follow the downloads on the Jett site, under Contributing."
echo "See what it's doing: docker compose logs -f node        Stop: ./start.sh stop"
