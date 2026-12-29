# jett-node

[![CI](https://github.com/HimanshuM685/jett-node/actions/workflows/ci.yml/badge.svg)](https://github.com/HimanshuM685/jett-node/actions/workflows/ci.yml)

Lend your computer to [Jett](https://github.com/HimanshuM685/jett). It answers AI calls with small open models, and you earn USDC on Stellar for each one.

Jett is a hackathon project on Stellar testnet, so for now earnings are testnet USDC.

## Start

You need [Docker](https://docs.docker.com/get-started/get-docker/), git, 3 GB of disk and at least 4 GB of free memory.

On the Jett site, open **Contributors** and click **Add contributor**. It gives you these commands with `.env` already filled in. By hand, it's:

```bash
git clone https://github.com/HimanshuM685/jett-node && cd jett-node
cp .env.example .env && chmod 600 .env     # then fill in the two blanks
docker compose up -d --build
```

The first start downloads the models, about 3 GB, and the terminal waits while it does (`docker compose logs -f models` in another one shows where it is). After that it takes seconds, and it comes back by itself when Docker starts.

## Update

```bash
git pull && docker compose up -d --build
```

## Look after it

| To | Run |
|---|---|
| See what's running | `docker compose ps -a` |
| See what it's doing | `docker compose logs -f` |
| Stop | `docker compose down` |

## Settings

They go in `.env`, without quotes. After a change, run `docker compose up -d`.

| Setting | Default | What it does |
|---|---|---|
| `JETT_COORDINATOR` | required | Where Jett is, ending in `/node`. For a Jett on this same computer with Docker Desktop: `ws://host.docker.internal:8787/node`. |
| `JETT_NODE_TOKEN` | required | Ties this computer to your account. Keep it secret: whoever has it can serve as your computer and read the prompts sent to it. |
| `JETT_MODELS` | all of them | Which models to download and offer, separated by commas. |
| `JETT_CAPACITY` | `1` | How many calls to answer at once, 1 to 64. |

## Models

| Model | Download | Licence |
|---|---|---|
| `qwen2.5-1.5b-instruct` | 1.1 GB | Apache 2.0 |
| `smollm2-1.7b-instruct` | 1.1 GB | Apache 2.0 |
| `llama-3.2-1b-instruct` | 0.8 GB | Llama 3.2 Community |

They're listed in [`models.json`](models.json), each pinned to an exact version and checked against its SHA-256. Jett only sends calls for the models it sells, so a new one has to be added to [Jett's `models.json`](https://github.com/HimanshuM685/jett/blob/main/models.json) too, with the same `id` and `context`.

Models run on the processor. On a Mac that's slower than it could be, because Docker there can't use the graphics chip.

## When something goes wrong

| What you see | What to do |
|---|---|
| `set it in .env` | `.env` is missing, or one of its two blanks is still blank. |
| `coordinator refused the node: HTTP 401` | The token is wrong or was removed. Add the computer again on the site. |
| `coordinator refused the node: HTTP 403` | Your account's wallet isn't ready. Open the dashboard and click **Try again** under Wallet. |
| `coordinator closed the connection` | Jett doesn't sell the models you offer. |
| `JETT_MODELS names ...` | A model name is misspelled. The message lists the right ones. |
| `wrong SHA-256` | A download broke and was removed. Run `docker compose up -d` to try again. |
| `does not match models.json` | An old or damaged model file. Delete the file it names from `models/`, then `docker compose up -d`. |
| `disconnected` again and again | Jett is down, or `JETT_COORDINATOR` is missing `/node`. It keeps trying every 3 seconds. |
| `llama` keeps restarting | Not enough memory. Offer one model with `JETT_MODELS`, or give Docker more memory. |

## How it works

`docker compose` starts three containers:

1. `models` downloads the models into `./models`, checks them and exits.
2. `llama` runs them with llama.cpp. Nothing outside can reach it.
3. `node` connects out to Jett and passes each call to `llama`.

It only makes outgoing connections, so there are no ports to open, and it never sees a wallet key. Jett shows your country and uptime publicly, never your address.

## Development

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

`src/main.rs` is the node, and `src/proto.rs` the messages it exchanges with the coordinator, described in [Jett's API docs](https://github.com/HimanshuM685/jett/blob/main/docs/API.md#ws-node-node-protocol). The coordinator has its own copy of `proto.rs`, so change both together: the `wire_format` test is the same in both repositories and fails if one side changes.
