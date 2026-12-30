# Graph Report - jett-node  (2026-12-30)

## Corpus Check
- Corpus is ~2,851 words - fits in a single context window. You may not need a graph.

## Summary
- 111 nodes · 135 edges · 14 communities (9 shown, 5 thin omitted)
- Extraction: 99% EXTRACTED · 1% INFERRED · 0% AMBIGUOUS · INFERRED: 2 edges (avg confidence: 0.9)
- Token cost: 0 input · 0 output

## Community Hubs (Navigation)
- Async WebSocket & Runtime
- Wire Protocol & Coordinator
- CI Workflow Pipeline
- Docker Compose Services
- Llama Container & Healthcheck
- Container Environment Variables
- Model Download & Verification
- Node Job Execution Loop
- Model Fetch Script
- Node Startup & Config
- Llama Server Launcher
- Result Encoding & Limits
- Job Input Validation
- Cargo Package Metadata

## God Nodes (most connected - your core abstractions)
1. `models` - 8 edges
2. `llama` - 8 edges
3. `run()` - 8 edges
4. `node` - 7 edges
5. `environment` - 6 edges
6. `environment` - 5 edges
7. `forward()` - 5 edges
8. `Job` - 5 edges
9. `ToNode` - 5 edges
10. `JobResult` - 5 edges

## Surprising Connections (you probably didn't know these)
- `Node Environment Configuration (.env)` --conceptually_related_to--> `config()`  [INFERRED]
  README.md → src/main.rs
- `Coordinator-Node Wire Format Contract` --rationale_for--> `wire_format()`  [EXTRACTED]
  README.md → src/proto.rs
- `Pinned Model SHA-256 Verification` --rationale_for--> `models`  [EXTRACTED]
  README.md → docker-compose.yml
- `forward()` --references--> `Job`  [EXTRACTED]
  src/main.rs → src/proto.rs
- `forward()` --references--> `JobResult`  [EXTRACTED]
  src/main.rs → src/proto.rs

## Import Cycles
- None detected.

## Communities (14 total, 5 thin omitted)

### Community 1 - "Wire Protocol & Coordinator"
Cohesion: 0.13
Nodes (10): Jett Coordinator, jett-node, Stellar Testnet USDC Earnings, Hello, Job, MAX_RESULT_BYTES, ToNode, Cancel (+2 more)

### Community 2 - "CI Workflow Pipeline"
Cohesion: 0.12
Nodes (15): env, CARGO_TERM_COLOR, jobs, rust, name, on, pull_request, push (+7 more)

### Community 3 - "Docker Compose Services"
Cohesion: 0.18
Nodes (9): llama, condition, build, depends_on, image, init, restart, services (+1 more)

### Community 4 - "Llama Container & Healthcheck"
Cohesion: 0.20
Nodes (10): models, interval, depends_on, entrypoint, healthcheck, image, restart, volumes (+2 more)

### Community 5 - "Container Environment Variables"
Cohesion: 0.22
Nodes (9): JETT_CAPACITY, JETT_COORDINATOR, JETT_LOCAL, JETT_NODE_TOKEN, LD_LIBRARY_PATH, LLAMA_HOST, PATH, environment (+1 more)

### Community 6 - "Model Download & Verification"
Cohesion: 0.22
Nodes (8): JETT_MODELS, build, command, environment, image, user, volumes, models

### Community 7 - "Node Job Execution Loop"
Cohesion: 0.70
Nodes (4): Cfg, forward(), local_models(), run()

### Community 9 - "Node Startup & Config"
Cohesion: 0.67
Nodes (3): Node Environment Configuration (.env), config(), main()

### Community 11 - "Result Encoding & Limits"
Cohesion: 0.67
Nodes (3): encode(), oversized_result_becomes_a_small_failure(), JobResult

## Knowledge Gaps
- **7 isolated node(s):** `jett-node`, `LLAMA_ARG_CORS_ORIGINS`, `Job`, `Cancel`, `Jett Coordinator` (+2 more)
  These have ≤1 connection - possible missing edges or undocumented components. (Counts symbols only; 60 node(s) total have ≤1 connection when file, concept and rationale nodes are included.)
- **5 thin communities (<3 nodes) omitted from report** — run `graphify query` to explore isolated nodes.

## Suggested Questions
_Questions this graph is uniquely positioned to answer:_

- **Why does `services` connect `Docker Compose Services` to `Llama Container & Healthcheck`, `Model Download & Verification`?**
  _High betweenness centrality (0.064) - this node is a cross-community bridge._
- **What connects `jett-node`, `LLAMA_ARG_CORS_ORIGINS`, `Job` to the rest of the system?**
  _7 weakly-connected nodes found - possible documentation gaps or missing edges._
- **Should `Async WebSocket & Runtime` be split into smaller, more focused modules?**
  _Cohesion score 0.11764705882352941 - nodes in this community are weakly interconnected._
- **Why does `llama` connect `Llama Container & Healthcheck` to `Docker Compose Services`, `Container Environment Variables`?**
  _High betweenness centrality (0.059) - this node is a cross-community bridge._
- **Should `Wire Protocol & Coordinator` be split into smaller, more focused modules?**
  _Cohesion score 0.1323529411764706 - nodes in this community are weakly interconnected._
- **Why does `node` connect `Docker Compose Services` to `Container Environment Variables`?**
  _High betweenness centrality (0.048) - this node is a cross-community bridge._
- **Should `CI Workflow Pipeline` be split into smaller, more focused modules?**
  _Cohesion score 0.125 - nodes in this community are weakly interconnected._