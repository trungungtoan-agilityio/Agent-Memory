# Architecture

## Parts

| Part | File(s) | Role |
|---|---|---|
| CLI | `src/cli.ts` | One binary: `worker`, `start/stop/status`, `hook <event>`, `mcp`, `context`, `search`. |
| Hooks client | `src/hooks/client.ts` | Runs inside each Claude Code hook. Reads the hook JSON on stdin, starts the worker if needed, posts the event. Never fails the hook (always exits 0). |
| Worker | `src/worker/server.ts` | `node:http` server on 127.0.0.1. Event endpoints, JSON API, viewer. |
| Ingest | `src/worker/ingest.ts` | Validates hook payloads (zod), applies privacy filters and tool skip rules, writes to the store. |
| Processor | `src/worker/processor.ts` | Drains the queue in batches per session; writes summaries on session end. One run at a time; retries with a cap. |
| Compressor | `src/compress/*` | `Compressor` interface; `ClaudeCompressor` uses structured outputs (`messages.parse` + zod) so answers always match the schema. |
| Store | `src/db/*` | `node:sqlite` with WAL, versioned migrations (`PRAGMA user_version`), FTS5 indexes kept in sync by triggers. |
| Context | `src/context/builder.ts` | Builds the SessionStart text within a token budget. |
| MCP | `src/mcp/server.ts` | stdio MCP server reading the store directly. |
| Viewer | `viewer/index.html` | Static page served by the worker; uses the JSON API. |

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
| `*_fts` | FTS5 external-content indexes, `unicode61 remove_diacritics 2` (accent-insensitive, e.g. Vietnamese). |

Add a migration by appending to `MIGRATIONS` in `src/db/schema.ts`; never edit an old one.

## Project identity

A session's project is the name of the nearest folder holding `.git`, else the folder's own name (`src/project.ts`). `AGENT_MEMORY_PROJECT` overrides it.

## Extension points

- **Another compressor** (local model, rules): implement `Compressor` and pass it to `Processor`.
- **Another context strategy**: replace `buildContext`; it only needs the store.
- **New MCP tool**: `server.registerTool(...)` in `src/mcp/server.ts`.
- **New hook event**: add it to `HOOK_EVENTS`, an ingest handler, a route, and `hooks/hooks.json`.
