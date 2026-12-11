# Architecture

## Parts

One binary, `agent-memory` (Rust, `crates/agent-memory/src`):

| Part | Module | Role |
|---|---|---|
| CLI | `main.rs`, `cli_code.rs`, `cli_memory.rs` | `hook`, `mcp`, `worker`, `start/stop/status`, code and memory commands. |
| Hook client | `hook.rs`, `http.rs` | Runs inside each Claude Code hook (~40 ms). Reads the hook JSON, adds the Claude Code pid, starts the worker if needed, posts the event over a tiny local HTTP client. Always exits 0. |
| Worker | `worker/server.rs` | tiny_http on 127.0.0.1, a few threads. Event endpoints, `/code/tool`, JSON API, the embedded viewer. |
| Ingest | `worker/ingest.rs` | Validates hook payloads, privacy filters, skip rules, claims and parallel-edit warnings, the pre-edit guard. Lock order: a code map is never locked while the memory store is held. |
| Processor | `worker/processor.rs` | Its own thread and connection: drains the queue in batches per session into observations and history; summaries at session end; retries with a cap. |
| Compressor | `worker/compressor.rs`, `claude.rs` | `Compressor` trait; `ClaudeCompressor` calls the Messages API over HTTPS (structured outputs with strict JSON schemas, refusal fallbacks, retries). |
| Memory store | `memory/store.rs`, `memory/schema.rs` | SQLite (rusqlite, bundled) with WAL, versioned migrations (`PRAGMA user_version`), FTS5 indexes kept in sync by triggers. |
| History, team | `memory/history.rs`, `memory/team.rs`, `memory/git_sync.rs`, `memory/transcript.rs` | Features / decisions / bugs with versions and steps; `.agentmem/` files; merged commits; Claude's words from the transcript. |
| Context | `memory/context.rs` | The SessionStart index within a token budget. |
| Code map | `code/*` | tree-sitter extraction, index (one SQLite per working tree), features, glossary, search, impact, guard, tools. Re-indexing runs in its own thread with its own connection (`worker/registry.rs`), watched with notify. |
| MCP | `mcp.rs` | JSON-RPC 2.0 on stdio, written by hand (no async runtime, ~6 MB per process). Code tools go to the worker. |
| Viewer | `viewer/index.html` | Static page embedded in the binary; uses the JSON API. |

## Data flow

```
PostToolUse hook ─▶ POST /events/tool ─▶ raw_events (status=pending)
                                             │  batch full / session end / 60 s sweep
                                             ▼
                                Processor.step(): compressor.observe(prompts, events)
                                             │
                          observations (+ observations_fts)   raw_events → done | failed
SessionEnd hook ─▶ POST /events/session-end ─▶ Processor.requestSummary() ─▶ summaries (+ summaries_fts)
SessionStart hook ─▶ POST /events/session-start ─▶ buildContext() ─▶ additionalContext
```

The queue lives in SQLite, so nothing is lost if the worker stops: pending events are picked up on the next start.

## Database

| Table | Content |
|---|---|
| `sessions` | One row per Claude Code session: project, cwd, status. |
| `prompts` | User prompts, numbered per session. |
| `raw_events` | Tool calls waiting for compression; `status`, `attempts`, `error`. |
| `observations` | `type` (decision, bugfix, feature, refactor, discovery, change), `title`, `narrative`, JSON `facts`/`concepts`/`files`. |
| `summaries` | Per session: `request`, `investigated`, `learned`, `completed`, `next_steps`. |
| `items`, `item_events` | History: feature / decision / bug with status, details, files, branch, commits, code-map `feature`, a `uid` and a `version` (+1 per change), and its steps. |
| `commits` | Default-branch commits read by git sync; a merge naming a branch closes its items. |
| `file_touches` | Which session edited or claimed which file (parallel work). |

Lifecycle columns on `observations` and `items`: `pinned` (always in context), `used_at` (last read in full), `deleted_at` (forgotten; hidden from every query, purged after 30 days). Observations also carry `branch`, `commit_sha` and `feature`.
| `*_fts` | FTS5 external-content indexes, `unicode61 remove_diacritics 2` (accent-insensitive, e.g. Vietnamese). |

Add a migration by appending to `MIGRATIONS` in `memory/schema.rs` (`CODE_MIGRATIONS` in `code/schema.rs` for the code index); never edit an old one.

## Project identity and scopes

A session's project is the **repository id** in a git working tree (origin URL without credentials, else the shared git dir), so clones and worktrees of one repository share memory; elsewhere it is the folder's name (`memory/context.rs`). `AGENT_MEMORY_PROJECT` overrides it.

| Scope | Where | What |
|---|---|---|
| personal | `~/.agent-memory/agent-memory.db` | observations, summaries, pins, the local copy of history |
| machine | `~/.agent-memory/code/` | code index per working tree, parse cache |
| team | `<repo>/.agentmem/` (committed) | glossary, feature names, history items and steps |

## Context at session start

`buildContext` gives an **index**, one line per thing, within `context.tokenBudget`: pinned items and observations, open work (features in progress, open bugs), recent sessions (asked → next), recent observations; then the code map's feature list. Bodies are read through MCP (`get_observations`, `history`), which records `used_at`.

## Extension points

- **Another compressor** (local model, rules): implement `worker::compressor::Compressor` and pass it to `worker::run`.
- **Another context strategy**: replace `memory::context::build_context`; it only needs the store.
- **New MCP tool**: add it to `mcp_tools.json` (name, description, input schema) and to `McpServer::call` (or `code::tools::run_code_tool` for a code tool).
- **New hook event**: add it to `hook::EVENTS`, an `Ingest` method, a route in `worker/server.rs`, and `hooks/hooks.json`.
- **Another language** for the code map: a grammar in `code/languages.rs` and, where its syntax differs, cases in `code/extract.rs`.
