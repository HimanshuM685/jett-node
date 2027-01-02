# jett-node

[![CI](https://github.com/HimanshuM685/jett-node/actions/workflows/ci.yml/badge.svg)](https://github.com/HimanshuM685/jett-node/actions/workflows/ci.yml)

Lend your computer to [Jett](https://github.com/HimanshuM685/jett). It answers AI calls with small open models, and you earn USDC on Stellar for each one.

Jett is a hackathon project on Stellar testnet, so for now earnings are testnet USDC.

## Start

You need [Docker](https://docs.docker.com/get-started/get-docker/), git, 4 GB of free memory and about 1 GB of disk for a small model.

On the Jett site, open **Dashboard**, then **Contributing**. Add a computer and pick the models it should run. The site gives you these commands with `.env` already filled in. By hand, it's:

```bash
git clone https://github.com/HimanshuM685/jett-node && cd jett-node
cp .env.example .env && chmod 600 .env     # then fill in the two blanks
./start.sh
```

The page then shows each model download, load and turn **Ready**. You can switch models on and off there at any time. The computer follows within about 20 seconds.

**With llama.cpp installed**, `start.sh` uses it, and with it your graphics chip. That's many times faster, above all on a Mac, where Docker can't use the graphics chip: `brew install llama.cpp`. After restarting the computer, run `./start.sh` again.

**Without it**, or if it's older than build 10828, Docker brings its own copy, which runs on the processor. It comes back by itself when Docker starts.

## Update

```bash
git pull && ./start.sh
```

If you're updating from a version that had `JETT_MODELS` in `.env`: that setting is gone, and the models you offered are switched on for you on the page. The files in `models/` are used again.

## Look after it

| To | Run |
|---|---|
| See what's running | `docker compose ps -a` |
| See what it's doing | `docker compose logs -f node` |
| See what your own llama.cpp says | `tail -f .llama/llama.log` |
| Stop | `./start.sh stop` |

A model you switch off stays in `models/`, so that switching it on again is quick. Delete its file to free the disk.

## Settings

They go in `.env`, without quotes. After a change, run `./start.sh`.

| Setting | Default | What it does |
|---|---|---|
| `JETT_COORDINATOR` | required | Where Jett is, ending in `/node`. For a Jett on this same computer with Docker Desktop: `ws://host.docker.internal:8787/node`. |
| `JETT_NODE_TOKEN` | required | Ties this computer to your account. Keep it secret: whoever has it can serve as your computer and read the prompts sent to it. |
| `JETT_CAPACITY` | `1` | How many calls to answer at once, 1 to 64. Each needs its own memory. |

## How long a call it takes

Memory grows with the length of a call. For each model, the node works out how long a call fits in this computer's memory, tells Jett, and only gets calls up to that length.

- On the processor it takes at most 32,768 tokens, and uses up to three quarters of the memory Docker has.
- On a graphics chip it uses that chip's memory less 1 GB.

After loading a model it times how fast a short and a longer text are read, and works out how long a text it can read before Jett stops waiting. A slow computer gets shorter calls.

On the processor, one model is loaded at a time. On a graphics chip, models that don't fit in its memory together take turns. Each switch costs a few seconds of loading.

## When something goes wrong

The Contributing page says what's wrong with a model. For the rest:

| What you see | What to do |
|---|---|
| `There's no .env here` or `set it in .env` | `.env` is missing, or one of its two blanks is still blank. |
| `coordinator refused the node: HTTP 401` | The token is wrong or was removed. Add the computer again on the site. |
| `coordinator refused the node: HTTP 403` | Your account's wallet isn't ready. Open the dashboard and click **Try again** under Wallet. |
| `disconnected` again and again | Jett is down, or `JETT_COORDINATOR` is missing `/node`. It keeps trying every 3 seconds. |
| `The program that runs the models isn't answering` | Run `./start.sh`. If it stays, look in `.llama/llama.log`, or `docker compose logs llama` if Docker brought llama.cpp. |
| `Not enough memory` or `It couldn't be loaded` | Pick a smaller model, close other programs, or give Docker more memory. |

## How it works

Two programs run:

1. `llama-server` from llama.cpp runs the models, either yours or the one in a container. Only this computer can reach it.
2. `node`, in a container, connects out to Jett, downloads the models you picked, has `llama-server` load them, and passes each call to it.

It only makes outgoing connections, so there are no ports to open, and it never sees a wallet key. Models come from huggingface.co and nowhere else, whatever Jett asks for, and each is checked against its SHA-256 before it's used. Prompts and answers stay in memory and are never written to disk. Jett shows your country and uptime publicly, never your address.

## Development

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

`src/main.rs` is the node, `src/models.rs` gets the models ready, and `src/proto.rs` has the messages it exchanges with the coordinator, described in [Jett's API docs](https://github.com/HimanshuM685/jett/blob/main/docs/API.md#ws-node-node-protocol). The coordinator has its own copy of `proto.rs`, so change both together: the `wire_format` test is the same in both repositories and fails if one side changes.
