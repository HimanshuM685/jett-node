# jett-node

[![CI](https://github.com/HimanshuM685/jett-node/actions/workflows/ci.yml/badge.svg)](https://github.com/HimanshuM685/jett-node/actions/workflows/ci.yml)

The program you run to serve AI models for [Jett](https://github.com/HimanshuM685/jett) and earn USDC on Stellar for the answers your machine gives.

It keeps a WebSocket connection open to a Jett coordinator and passes each job to a model server on your machine, usually `llama-server` from llama.cpp. It only makes outgoing connections, so it works from behind a home router with no ports to open. It never sees a wallet key: you set the address you're paid at in the web app.

**Where we are:** Jett is a hackathon project on Stellar testnet, so earnings are testnet USDC. The node isn't locked down in a sandbox yet.

## Before you start

Sign in to the Jett web app and open "Run a node". Set the Stellar address you want to be paid at, then create a node token. The token is shown once. The page also shows the coordinator address to use.

You need about 3 GB of disk for the three models, `python3` and `curl`. Then get the code and make your `.env`:

```bash
git clone https://github.com/HimanshuM685/jett-node && cd jett-node
cp .env.example .env && chmod 600 .env
```

Open `.env` and fill in the two blanks, `JETT_COORDINATOR` and `JETT_NODE_TOKEN`. Then pick one of the two ways below. Both read the same `.env`.

## Run it with Cargo

You need [Rust](https://rustup.rs) and [llama.cpp](https://github.com/ggml-org/llama.cpp) (`brew install llama.cpp` on a Mac). On a Mac this is the faster way, because Docker there can't use the GPU.

```bash
./scripts/run.sh
```

It builds the node, downloads the models the first time, and starts the model server and the node. It prints `connected to ..., offering ...` when it's in. If the connection drops, it tries again every 3 seconds. Ctrl-C stops both.

If you already have a model server, set `JETT_LOCAL` in `.env` to its address, for example `http://127.0.0.1:8080`. The script then starts only the node.

## Run it with Docker

This runs the model server and the node together, on the CPU.

```bash
./scripts/fetch-models.sh
docker compose up -d --build
docker compose logs -f node
```

Inside a container, `localhost` is the container itself. To try it against a Jett running on the same computer with Docker Desktop, use `JETT_COORDINATOR=ws://host.docker.internal:8787/node`. On a server, use Jett's public `wss://` address.

If you already have a model server, run only the node:

```bash
docker build -t jett-node .
docker run -d --restart unless-stopped --name jett-node --network host \
  --env-file .env -e JETT_LOCAL=http://127.0.0.1:8080 \
  jett-node
```

Leave the values in `.env` without quotes. `docker run` would send the quotes as part of your token, and the coordinator would refuse it with HTTP 401.

`--network host` lets the container reach a server on `127.0.0.1` on Linux. With Docker Desktop, leave it out and use `http://host.docker.internal:8080` instead.

## Settings

Put them in `.env`, or set them as environment variables, which win over `.env`.

| Variable | Default | What it does |
|---|---|---|
| `JETT_COORDINATOR` | none, required | The coordinator's WebSocket address, ending in `/node`. |
| `JETT_NODE_TOKEN` | none, required | Your node token. Earnings go to the account that created it. |
| `JETT_LOCAL` | set for you | Base URL of the model server. `scripts/run.sh` and Docker Compose set it. If you start the node any other way, it's required. |
| `JETT_MODELS` | everything the model server lists | Which models to offer, separated by commas. |
| `JETT_CAPACITY` | `1` | How many jobs to take at once, 1 to 64. If you start `scripts/llama.sh` yourself, set the same value there. |
| `LLAMA_HOST` | `127.0.0.1` | Where `scripts/llama.sh` listens when you start it yourself. |
| `LLAMA_PORT` | `8080` | Port for the model server. Docker Compose ignores it. |

Keep the token private. Anyone who has it can serve as your node and read the prompts sent to it. If it leaks, revoke it on the "Run a node" page.

## Models

[`models.json`](models.json) lists the models to download. Each one is pinned to an exact version and checked against its SHA-256.

| Model | Download size (Q4_K_M) | Licence |
|---|---|---|
| `qwen2.5-1.5b-instruct` | 1.1 GB | Apache 2.0 |
| `smollm2-1.7b-instruct` | 1.1 GB | Apache 2.0 |
| `llama-3.2-1b-instruct` | 0.8 GB | Llama 3.2 Community |

You only get jobs for models the coordinator sells, which `GET https://<jett-host>/v1/models` lists. Prices and tokenizers are in [Jett's own `models.json`](https://github.com/HimanshuM685/jett/blob/main/models.json). A model needs the same `id` and `context` in both files.

Any OpenAI-compatible server works in place of `llama-server`, as long as it uses the same model ids.

What a node earns is in [Jett's README](https://github.com/HimanshuM685/jett#models-prices-and-what-a-node-earns). It's very little, so this makes sense on a machine that's on anyway.

## When something goes wrong

| Message | Cause and fix |
|---|---|
| `port 8080 is in use` | Another program has that port. Set `LLAMA_PORT` to a free one in `.env`. |
| `coordinator refused the node: HTTP 401` | The token is unknown or revoked. Create a new one. |
| `coordinator refused the node: HTTP 403` | Your account has no valid payout address. Set one on the "Run a node" page. |
| `coordinator closed the connection` | The coordinator sells none of the models you offer. Compare with its `/v1/models`. |
| `JETT_MODELS names ..., but ... does not list it` | The model server doesn't have that model. Check the spelling, and `curl $JETT_LOCAL/v1/models`. |
| `disconnected: error sending request for url` | The model server isn't running, or `JETT_LOCAL` is wrong. |
| `disconnected` again and again over `wss://` | The coordinator is down, or `JETT_COORDINATOR` is missing the `/node` path. |

## Development

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

| Path | What it is |
|---|---|
| `src/main.rs` | The node. |
| `src/proto.rs` | The messages it exchanges with the coordinator. |
| `models.json` | The models to download. |
| `scripts/` | `run.sh` runs everything; `fetch-models.sh` and `llama.sh` are its parts. |

The protocol is described in [Jett's API docs](https://github.com/HimanshuM685/jett/blob/main/docs/API.md#ws-node-node-protocol). The coordinator has its own copy of `proto.rs`, so change both together. The `wire_format` test is the same in both repositories and fails if the JSON changes on one side.

To test this node against the real coordinator and real models, use the `real_models` test in the [jett repository](https://github.com/HimanshuM685/jett#development).
