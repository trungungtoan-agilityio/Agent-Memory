# agent-memory

Persistent memory for [Claude Code](https://code.claude.com). agent-memory records what happens in each session, compresses it with Claude into short, searchable **observations** and **session summaries**, and brings the relevant ones back when a new session starts.

```
Claude Code ──hooks──▶ worker (127.0.0.1) ──▶ SQLite + FTS5 ◀── MCP tools (search, timeline, …)
                          │                        ▲
                          └── Claude API (compress) ┘          viewer: http://127.0.0.1:37888
```

## What it does

| Moment | What happens |
|---|---|
| **SessionStart** | Recent summaries and an index of recent observations for the project are added to Claude's context. |
| **UserPromptSubmit** | The prompt is stored (without `<private>…</private>` parts). |
| **PostToolUse** | The tool call (input and output, cleaned and cut to size) is queued. |
| *Background* | The worker sends queued calls to Claude in batches and stores the observations it writes. |
| **Stop** | Claude's new messages are read from the transcript; the queue is compressed. |
| **SessionEnd** | Remaining calls are processed and a session summary is written. |

Claude can look further back on its own with the MCP tools `search`, `timeline`, `get_observations` and `recent_sessions`. What a new session gets is an **index** (one line per pinned thing, open bug or feature, recent session and observation); `pin` keeps something in it, `forget` hides what is wrong (restorable for 30 days).

## Team: shared memory in the repository (`.agentmem/`)

`agent-memory team init` creates `<repo>/.agentmem/`; commit it. From then on, on every machine:

| File | What | Who writes it |
|---|---|---|
| `glossary.yml` | `phiếu thu: receipt` — words people use → words in the code | anyone, Claude (`glossary` tool), `map --label` |
| `features.json` | name, other names, summary of each code-map feature; wins over generated names | anyone, `map --label` |
| `history/<id>/item.json` | one feature, decision or bug | the worker, when an item is created or changes |
| `history/<id>/steps/<id>.json` | each step of it | the worker |

- One file per item and per step, so work on different branches adds different files and rarely conflicts; the history travels with the branch and is reviewed in its pull request.
- At session start the worker reads what teammates committed into the local database (newer item wins, steps are merged), then syncs git; a newer `item.json` on disk is never overwritten.
- `agent-memory team sync` does the same by hand and writes every item.
- The code index itself is not shared: each machine builds it (fast, from the parse cache).

## History: features, decisions, bugs

Besides observations, the compressor keeps **items** for each repository (identified by its origin URL, so a team can share them later):

| Kind | Statuses | Details kept |
|---|---|---|
| feature | in_progress → in_review → merged / abandoned | context, files, branch, commits |
| decision | accepted → superseded | context, decision, why, alternatives rejected |
| bug | open → fixing → fixed / wontfix | symptom, cause, fix, test |

- Each item has **steps** (status changes and notes with session, branch and commit), and the **code-map feature** its files belong to.
- Claude's own words are read from the session transcript at every **Stop** (end of a turn), so reasons and decisions discussed in chat are kept, not only tool calls.
- Observations carry the **branch and commit** they were made on.
- **Git sync** (at session start, or `agent-memory sync`): new commits of the default branch are stored; a merge or squash commit that names a branch marks that branch's features *merged* and its bugs *fixed*.
- MCP `history` (filter by kind, status, feature, words); `find_feature` also shows the history of the features it finds.
- `agent-memory export [dir]` writes FEATURES.md, DECISIONS.md and BUGS.md (default `.agentmem/docs/`) to commit for the team.

## Code map (index)

agent-memory also keeps an index of the code itself, so Claude can find existing code instead of grepping file by file (and rewriting what already exists).

- Parses TypeScript, TSX and JavaScript with tree-sitter (WASM, no native build).
- Records functions, classes, methods, components, types, routes (Express-style and Nest decorators), event emit/listen by name, tests, imports, calls, `new` and JSX renders.
- Links imports to files (relative paths, `tsconfig` path aliases) and calls to definitions.
- Incremental: only files whose content changed are parsed again.
- MCP tools: `where_is` (find code by words; camelCase is split, Vietnamese accents are ignored) and `symbol_info` (definition, members, what it uses, who uses it).

```bash
node dist/cli.js index              # index the current working tree
node dist/cli.js where receipt pay  # find code
node dist/cli.js info ReceiptService
```

Indexes live in `~/.agent-memory/code/`, one per working tree.

### Many sessions, worktrees and branches at once

- **One shared worker** holds the code index of every working tree on the machine. MCP servers (one per Claude Code window) only forward code-tool calls to it and stay small; without a worker they fall back to indexing in-process (`AGENT_MEMORY_LOCAL_CODE=1` forces this).
- **Parse cache by file content** (`~/.agent-memory/code/parse-cache.db`): worktrees and branches of one repository share most files, so the second worktree indexes almost without parsing.
- **File watching**: a save or `git checkout` marks the tree dirty and it is re-indexed ~1.5 s later. Indexing yields to the worker between files, so hooks are answered while it runs.
- Only **git working trees** are indexed (never a home or temp folder), and at most `codeMap.maxFiles` (default 50,000) source files.
- **Who works where**: every Edit/Write is recorded per session with its branch and worktree. Before an edit, the PreToolUse check also warns when another active session (another window, worktree or branch of the same clone) edited or claimed the same file in the last 2 hours. MCP `claim` (files, or a folder ending in `/`, with a note) and `who_is_working`. Claims end with the session.

### Impact and checks before editing

- MCP `impact`: before changing a function, class, component or file, everything that can break: direct and indirect callers, importers, UI that renders it, routes it handles, the other side of the events it emits or listens to, and the tests to run. CLI: `agent-memory impact <name|path>`.
- MCP `similar_code`: before writing something new, existing definitions with nearly the same name words.
- A **PreToolUse** hook on Edit/MultiEdit/Write checks each edit: it warns when the changed symbol is used from `guard.impactFiles` (default 3) or more other files, handles a route, or emits/listens to events others use, and when a new definition looks like existing code. `guard.mode`: `block-once` (default: refuses the first time so Claude looks at the impact or the similar code, then lets the same edit through), `warn` (only tells Claude), or `off`.

### Features and the glossary (Vietnamese / product words)

Files are grouped into **features** from their folders and file names (`src/receipts/*`, `ReceiptForm.tsx`, `useReceipt.ts` → *receipt*). `agent-memory map --label` asks Claude to name each feature and give the words the team uses for it (`aliasLanguage`, default Vietnamese), and to propose **glossary** entries such as `phiếu thu: receipt`.

- Searches translate those words: `where_is "tạo phiếu thu"` finds `ReceiptService.createReceipt`.
- MCP: `find_feature` (files, entry points, tests, events of the feature a request is about), `feature_map`, `glossary` (look up / add).
- A new session gets a short feature map (`codeMap.contextTokens`, default 1200) with a reminder to use these tools before grepping or writing new code.
- The glossary is a plain file anyone can edit: `.agentmem/glossary.yml` in the repo when it exists (shared with the team), else next to the personal index.

```bash
node dist/cli.js map --label                  # name features, grow the glossary (Claude API)
node dist/cli.js feature đăng ký học
node dist/cli.js glossary "phiếu thu = receipt, payment receipt"
```

## Rust (in progress)

agent-memory is moving to Rust, one part at a time, keeping the same data formats, CLI, hooks and MCP tools (`crates/agent-memory`).

| Part | Status | Measured on a 2-core Linux ride |
|---|---|---|
| Hook client (`agent-memory hook <event>`) | **Rust** | ~40 ms per hook instead of ~650 ms; peak memory ~2.3 MB instead of ~72 MB |
| Code index, search, impact, guard | **Rust** (CLI: `index`, `where`, `info`, `impact`, `feature`, `map`, `glossary`) | midday (2,027 files): first index ~10 s instead of ~23 s (parsed in parallel), re-index ~0.15 s instead of ~1.4 s, ~84 MB instead of ~195 MB; same search results (10/12 in the top 5) |
| Worker, MCP server | **Rust** (`agent-memory worker`, `agent-memory mcp`; opt in with `AGENT_MEMORY_WORKER_CMD`, default switches in phase 5) | 4 sessions on midday: ~103 MB in all instead of ~541 MB (each MCP process ~6 MB instead of ~82 MB); first answer ~14 s instead of ~32 s |
| Claude API calls | **Rust** (HTTPS with rustls; structured outputs, refusal fallbacks, retries on 429/5xx) for the worker's compressor and `map --label` | credentials: `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` (no `ant auth login` profile yet) |

Build the binary with `npm run build:rust` (needs [Rust](https://rustup.rs)); it is copied to `bin/agent-memory`. The hooks use it when it is there and fall back to Node otherwise. The Rust index is kept in its own file (`*.rs.db`, `parse-cache.rs.db`) until the worker moves to Rust. Until the worker is in Rust, the binary starts the TypeScript worker (`dist/cli.js`), or the command in `AGENT_MEMORY_WORKER_CMD` (a JSON array).

## Requirements

- Node.js **22.13+** (uses the built-in `node:sqlite`; no native modules)
- Claude API credentials, found the SDK's usual way: `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, or a profile from `ant auth login`

## Install as a Claude Code plugin

```bash
git clone <this repo> agent-memory && cd agent-memory
npm ci && npm run build
claude plugin marketplace add "$PWD"
claude plugin install agent-memory@agent-memory
```

The worker starts on its own the first time a hook runs. You can also manage it by hand:

```bash
node dist/cli.js start     # background worker
node dist/cli.js status    # is it up, and counts
node dist/cli.js stop
node dist/cli.js context   # what a new session in this folder would get
node dist/cli.js search sqlite lock
```

Open **http://127.0.0.1:37888** to browse and search the memory.

## Settings

`~/.agent-memory/settings.json` (every field optional):

```json
{
  "port": 37888,
  "model": "claude-opus-5-5",
  "effort": "low",
  "batchSize": 10,
  "maxToolChars": 6000,
  "skipTools": ["TodoWrite", "ListMcpResourcesTool", "mcp__agent-memory__*"],
  "context": { "summaries": 5, "observations": 30, "tokenBudget": 4000 },
  "maxAttempts": 3,
  "guard": { "mode": "block-once", "impactFiles": 3 },
  "codeMap": { "aliasLanguage": "Vietnamese", "contextTokens": 1200 }
}
```

- `model` / `effort`: the compression model. `effort: "low"` keeps it cheap; for a cheaper model set e.g. `"model": "claude-haiku-5-5"`.
- Requests use server-side refusal fallbacks (`fallbacks: "default"`), so a declined batch is retried on a fallback model inside the same call.

Environment: `AGENT_MEMORY_HOME` (data folder, default `~/.agent-memory`), `AGENT_MEMORY_PORT`, `AGENT_MEMORY_PROJECT` (force the project name).

## Privacy

- Anything between `<private>` and `</private>` is removed before storage; a prompt that is entirely private is not stored.
- Tool inputs and outputs are cut to `maxToolChars`.
- The worker listens on `127.0.0.1` only. Data stays in `~/.agent-memory/agent-memory.db`, except what is sent to the Claude API for compression.

## Development

```bash
npm ci
npm run typecheck && npm run lint && npm test
npm run build
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for how it fits together and [docs/FEATURES.md](docs/FEATURES.md) for the feature list and what is planned.

## License

MIT
