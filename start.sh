#!/usr/bin/env bash
# Starts this computer as a Jett contributor. Run it again to update (after `git pull`), or after
# restarting the computer. `./start.sh stop` stops everything.
#
# If llama.cpp is installed, it runs the models, because it can use the graphics chip. If not, Docker
# brings its own copy, which uses the processor.
set -euo pipefail
cd "$(dirname "$0")"

export LLAMA_PORT="${LLAMA_PORT:-8417}"
RUN=.llama # not in models/: the node's container can write there, and this script trusts what's here
PID=$RUN/llama.pid LOG=$RUN/llama.log
MIN_BUILD=10828 # the first llama.cpp that runs every model Jett offers

stop_llama() {
  [ -f "$PID" ] || return 0
  local pid; pid="$(cat "$PID")"
  rm -f "$PID"
  # llama.sh: still waiting for the node, so not llama-server yet
  case "$(ps -p "$pid" -o command= 2>/dev/null)" in *llama-server* | *scripts/llama.sh*) ;; *) return 0 ;; esac
  local models; models="$(pgrep -P "$pid" || true)" # it runs each model in a process of its own
  kill "$pid" 2>/dev/null || true
  for _ in 1 2 3 4 5 6; do kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
  # shellcheck disable=SC2086
  kill -9 "$pid" $models 2>/dev/null || true # it was in the middle of a long answer
}

# Whether something listens on llama-server's port.
port_open() { (exec 3<>"/dev/tcp/127.0.0.1/$LLAMA_PORT") 2>/dev/null; }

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

if [ ! -d "$RUN" ]; then # older versions kept them in models/
  mkdir "$RUN"
  mv models/llama.pid "$PID" 2>/dev/null || true
  rm -f models/llama.log
fi

if [ "${1:-}" = stop ]; then
  stop_llama # first: it works without Docker too
  docker compose down
  exit
fi

[ -f .env ] || { echo "There's no .env here. The Jett site gives you one: Contributing, Add a computer." >&2; exit 1; }
docker info >/dev/null 2>&1 || { echo "Docker isn't running. Start it, then run this again." >&2; exit 1; }
config="$(docker compose config)" # stops here, and says why, if a blank in .env isn't filled in
mkdir -p models
for f in models models/models.ini; do # Docker makes them someone else's if it was started without this script
  [ ! -e "$f" ] || [ -w "$f" ] || { echo "You can't write to $f. Run this, then try again: sudo chown -R $(id -u):$(id -g) models" >&2; exit 1; }
done
stop_llama
export JETT_USER; JETT_USER="$(id -u):$(id -g)" # so that the files in models/ are yours

if have_llama; then
  # Its list of graphics chips has lines like "MTL0: Apple M5 (12124 MiB, 12123 MiB free)".
  # The same chip can be there once as CUDA0 and once as Vulkan0, so only the first kind counts.
  memory="$(llama-server --list-devices 2>/dev/null | sed -nE 's/^ *([A-Za-z]+)[0-9]+: .*\(([0-9]+) MiB.*/\1 \2/p' | awk 'NR == 1 { kind = $1 } $1 == kind { s += $2 } END { print s + 0 }')"
  models_max=1
  if [ "$memory" -gt 2048 ]; then
    export JETT_MEMORY_MB=$((memory - 1024)) JETT_CONTEXT=1000000000
    models_max=0 # as many as fit: llama-server knows how much memory the chip has
    echo "Using the installed llama.cpp, with the graphics chip."
  else
    echo "Using the installed llama.cpp, on the processor."
  fi
  if [ "$(docker info --format '{{.OperatingSystem}}')" = "Docker Desktop" ] || [ "$(uname)" = Darwin ]; then
    node="{\"environment\": {\"JETT_LOCAL\": \"http://host.docker.internal:$LLAMA_PORT\"}}"
  else
    # host: the only way to a server that listens on this computer only
    node="{\"network_mode\": \"host\", \"environment\": {\"JETT_LOCAL\": \"http://127.0.0.1:$LLAMA_PORT\"}}"
  fi
  docker compose rm -sf llama >/dev/null 2>&1 || true # from before llama.cpp was installed
  if port_open; then
    echo "Another program uses port $LLAMA_PORT. Stop it, or pick a free port: LLAMA_PORT=8418 ./start.sh" >&2
    exit 1
  fi
  capacity="$(sed -nE 's/^ *JETT_CAPACITY: "?([0-9]+)"?$/\1/p' <<<"$config" | head -1)" # what the node gets
  # The node has no key to send, and nobody else should reach this.
  env -u LLAMA_API_KEY LLAMA_HOST=127.0.0.1 JETT_CAPACITY="$capacity" JETT_MODELS_MAX="$models_max" \
    nohup scripts/llama.sh >"$LOG" 2>&1 </dev/null &
  echo $! >"$PID"
  docker compose -f docker-compose.yml -f - up -d --build --no-deps node <<<"{\"services\": {\"node\": $node}}" \
    || { stop_llama; exit 1; }
  tries=0
  until port_open; do # it starts once the node has written its settings
    if ! kill -0 "$(cat "$PID")" 2>/dev/null || [ $((tries += 1)) -gt 60 ]; then
      echo "llama.cpp didn't start. The end of $LOG, and of the node's log:" >&2
      tail -5 "$LOG" >&2
      docker compose logs --tail 5 node >&2
      stop_llama
      exit 1
    fi
    sleep 1
  done
else
  docker compose pull -q llama || true # an older copy may not know the newest models
  docker compose up -d --build
fi

echo "Started. Pick models and follow the downloads on the Jett site, under Contributing."
echo "See what it's doing: docker compose logs -f node        Stop: ./start.sh stop"
