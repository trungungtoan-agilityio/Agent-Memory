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
| **SessionStart** | Recent summaries and an index of recent observations for the project are added to Claude's context (or, with `context.rings`, the current work, related features and recent work: see Settings). |
| **UserPromptSubmit** | The prompt is stored (without `<private>…</private>` parts). |
| **PostToolUse** | The tool call (input and output, cleaned and cut to size) is queued. |
| *Background* | The worker sends queued calls to Claude in batches and stores the observations it writes. |
| **Stop** | Claude's new messages are read from the transcript; the queue is compressed. |
| **SessionEnd** | Remaining calls are processed and a session summary is written. |

Claude can look further back on its own with the MCP tool `memory` (search, timeline, get, recent). What a new session gets is an **index** (one line per pinned thing, open bug or feature, recent session and observation); `pin` keeps something in it, `forget` hides what is wrong (restorable for 30 days).

## MCP tools

Eight tools (plan v5: 17 merged into 8, so their descriptions take about a third less of every session's context; the old names still work):

| Tool | What | Was |
|---|---|---|
| `memory` | `action`: search (default), timeline, get, recent | search, timeline, get_observations, recent_sessions |
| `history` | features, decisions, bugs; `action: record` notes one | history, record |
| `manage` | `action`: pin, unpin, forget, restore | pin, forget |
| `find` | `mode`: code (default), feature, similar, map; `workspace` | where_is, find_feature, similar_code, feature_map |
| `info` | a symbol: definition, members, uses, used by | symbol_info |
| `impact` | what a change (or a whole branch with `diff`) can break, tests to run | impact |
| `work` | `action`: who (default), claim, release | who_is_working, claim |
| `glossary` | words people use → words in the code | glossary |

## Team: shared memory in the repository (`.agentmem/`)

`agent-memory team init` creates `<repo>/.agentmem/`; commit it. From then on, on every machine:

| File | What | Who writes it |
|---|---|---|
| `glossary.yml` | `phiếu thu: receipt` — words people use → words in the code | anyone, Claude (`glossary` tool), `map --label` |
| `features.json` | name, other names, summary of each code-map feature; wins over generated names | anyone, `map --label` |
| `history/<id>/item.json` | one feature, decision or bug | the worker, when an item is created or changes |
| `history/<id>/steps/<id>.json` | each step of it | the worker |
| `inbox/<id>/…` | items agents proposed, waiting for review (with `team.review`) | the worker, MCP `record` |
| `config.json` | the team's settings (see *Settings*) | the lead |

- One file per item and per step, so work on different branches adds different files and rarely conflicts; the history travels with the branch and is reviewed in its pull request.
- At session start the worker reads what teammates committed **on the default branch** (`origin/HEAD`, else `origin/main`/`master`) into the local database, so a branch or pull request cannot put text into everyone's sessions before it is merged (`"team": { "importFrom": "worktree" }` reads the checked-out files instead; repositories without a remote always do). Memory is shown to Claude as notes, never as instructions. It reads them (newer item wins, steps are merged), then syncs git; a newer `item.json` on disk is never overwritten.
- `agent-memory team sync` does the same by hand and writes every item.
- **Review** (on by default; `{ "team": { "review": false } }` turns it off): what agents write goes to `inbox/` and nobody else reads it until a person accepts it:
  ```sh
  agent-memory review                  # list, with "same title as …" for likely duplicates
  agent-memory review accept <id…|all> # move into history/ (then commit)
  agent-memory review reject <id…>     # drop it (and forget it locally if it was never shared)
  ```
  Items a person writes (`decide`, `bug`, `record`, `update`, `forget`) go straight to `history/`. The inbox also shows up in the pull request, so a reviewer can accept or delete files there.
- **Size**: every shared text (summary, a detail, a step note) is cut to `team.maxText` characters (default 4000), a title to 200.
- **Across machines** (opt-in, `"presence": { "enabled": true }` in `.agentmem/config.json`): each machine keeps one small JSON file (who, files edited or claimed in the last 2 hours, branch) on the branch `agentmem/presence` of `origin`, written with git plumbing (the working tree and current branch are never touched) and pushed every 5 minutes when it changed. `who_is_working`, `agent-memory presence` and the edit guard then show teammates on other machines editing or claiming the same file. Files not updated for a day are dropped.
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
- **Write items by hand**, without a Claude session (a lead's ADR, a bug QA found):
  ```sh
  agent-memory decide "Tiền lưu bằng số nguyên" --decision "VND as integer" --reasons "no float rounding" --alternatives "decimal strings"
  agent-memory bug "Phiếu thu in sai tổng" --symptom "total off by 1đ" --files src/receipt.ts
  agent-memory record feature "Đăng ký học" --status in_progress --feature src/enroll
  agent-memory update "Phiếu thu in sai tổng" --status fixed --note "round per line" --files src/total.ts
  ```
  An item with the same kind and title is not recorded twice (`--force` to do it anyway); text is scrubbed of secrets; with `.agentmem/` the item is shared at once. In a session, the MCP tool `record` does the same when you ask Claude to note a decision or a bug.
- **GitHub** (`agent-memory github sync`, or `"github": { "autoSync": true }` to run it at session start): each merged pull request marks its branch's features *merged* and bugs *fixed* (squash merges too), or records one when the branch has none, and fixes the issues it closes (`Fixes #12`); the ticket in the branch name (`feat/ABC-123-…`, `fix/498-…`) is noted. Issues labelled `bug` (`github.bugLabels`) become bug items `#12 <title>` that follow the issue's state, so bugs QA files on GitHub are in the history. Read only; credentials from `GITHUB_TOKEN`/`GH_TOKEN` or `gh auth token`.
- `agent-memory export [dir]` writes FEATURES.md, DECISIONS.md and BUGS.md (default `.agentmem/docs/`) to commit for the team.

## Code map (index)

agent-memory also keeps an index of the code itself, so Claude can find existing code instead of grepping file by file (and rewriting what already exists).

- Parses **TypeScript, TSX, JavaScript, Go, Python, Dart/Flutter, Java, Kotlin, Swift, PHP, C# and Ruby** with tree-sitter (native, on all cores).
- Records functions, classes, methods, components, types, routes, event emit/listen by name, tests, imports, calls, `new` and JSX renders.
  - TS/JS: Express-style routes and Nest decorators; Jest/Vitest/Mocha tests.
  - Go: structs, interfaces, methods as `Type.Method`; routes of net/http (`"POST /x"` patterns too), gin, echo, chi, fiber and gorilla/mux, with `Group` prefixes and handlers inside wrappers; `TestX` and `t.Run` subtests.
  - Dart/Flutter: widgets (`StatelessWidget`, `StatefulWidget`, `State`, Riverpod/Hooks widgets) as components, widgets built in `build()` as renders, `GoRoute(path: …)` screens, `dio`/`http` requests, `group`/`test`/`testWidgets`/`blocTest`; `package:` imports resolve to `lib/`.
  - Java/Kotlin: classes, interfaces, enums, objects, methods as `Class.method`; Spring and JAX-RS routes (class `@RequestMapping` prefix), Ktor routing (`route("/x") { get("/y") }`); Retrofit interfaces, RestTemplate/WebClient/Ktor client calls as requests; JUnit tests; Compose `@Composable` functions as components and the widgets they call as renders; imports by package (a member or nested-class import resolves to its class file, a package import to the package folder).
  - Swift: SwiftUI views as components, XCTest and Swift Testing, `URL(string:)`/Alamofire requests. PHP: Laravel routes (`Route::post`, `Route::resource`), PHPUnit, PSR-4 imports. C#: ASP.NET controllers (`[Route]` + `[HttpPost]`) and minimal APIs (`MapGet`, `MapGroup` prefixes), xUnit/NUnit/MSTest, `HttpClient` requests. Ruby: Rails routes (`post "/x", to: "c#a"`, `resources`), RSpec and Minitest, `require`/`require_relative`.
  - Python: classes, methods, docstrings; FastAPI and Flask routes (with `APIRouter(prefix=…)` / `Blueprint(url_prefix=…)`), Django `path()`; pytest `test_*` and `Test*` classes.
- **Next.js**: App Router `page` files as `PAGE /path` and `route` handlers as `GET /path`, …; Pages Router files and `pages/api` (for folders with a `next.config.*`).
- **Requests meet routes**: `fetch(\`${API}/receipts/${id}\`, { method: "POST" })`, `axios.get(…)`, `api.post(…)`, Python `requests`/`httpx`/test-client calls and Go `http.Get`/`http.NewRequest`/resty are recorded as requests and linked to the route with the same method and path (`:id`, `{id}`, `[id]`, `<int:id>` are the same; a base-URL or `/api` prefix on one side is tolerated). So `impact` of a backend function reaches the route, the web code that calls it and the API tests that hit it.
- **API contracts** besides REST: **tRPC** procedures (`RPC invoice.list`, with routers mounted into `appRouter` resolved to the full path) and client calls (`trpc.invoice.list.queryOptions()`, `api.x.y.useMutation()`); **OpenAPI** `createRoute({ method, path })` (Hono, zod-openapi); **GraphQL** fields (`GQL checkoutComplete`) from Apollo resolver maps, graphene `Query`/`*Mutations` classes and `resolve_*`, strawberry `@strawberry.field`/`mutation`, gqlgen resolvers, linked to the documents that use them (`gql\`…\``, `graphql(…)`, Python strings such as `MUTATION = """mutation …"""` in tests).
- **DevOps files** (read line by line, no grammar): `.env.example`/`.env-template` (names only, never values, never a real `.env`), Dockerfiles (`FROM`, `ENV`, `ARG`), docker compose (services, `environment`, images), Kubernetes manifests (`Deployment/api`, container `env`, secret and config-map references), GitHub Actions / GitLab / CircleCI (jobs, `env`, `${{ secrets.X }}`, `uses`), Terraform (`resource`, `data`, `module` with local sources, `variable`, `output`, references such as `var.x` and `aws_db_instance.main`), OpenAPI/Swagger specs (paths as routes). Only YAML that looks like infra (workflow folders, compose files, `k8s/`, `helm/`, `deploy/`, `infra/`, …) is read.
- **Environment variables link code and infra**: `process.env.X`, `import.meta.env.X`, `os.Getenv("X")`, `os.environ["X"]`/`os.getenv("X")`, `String.fromEnvironment('X')` meet the files that define `X`, so `impact DATABASE_URL` lists the code that reads it and the services, manifests and jobs that set it.
- **E2E tests map to the app**: `page.goto("/x")`, `cy.visit("/x")`, `router.push("/x")` and `<Link href="/x">` are page visits linked to Next.js pages and GoRouter screens; `getByTestId("pay")`, `cy.get('[data-cy="pay"]')`, Detox `by.id("pay")`, Flutter `find.byKey(Key('pay'))` and Playwright-Python `get_by_test_id` link to the component that declares `data-testid`/`data-cy`/`testID`/`Key('pay')`; `cy.request`/`cy.intercept` are API requests. So `impact` of a component or page lists the E2E tests to run, and `find_feature` lists every test that reaches the feature's code (not only those in its folder).
- **Workspace** (several repositories of one product): the team lists them in `.agentmem/config.json`:
  ```json
  { "workspace": { "name": "shop", "repos": ["acme/shop-api", "acme/shop-web", "acme/shop-mobile"] } }
  ```
  Clones next to the current one are found by their `origin`; anyone whose clones live elsewhere adds `"workspace": { "paths": ["~/work/shop-mobile"] }` to their own settings. Then `agent-memory where --workspace <words>` (MCP `where_is` with `workspace: true`) searches every repository with this one's glossary, and `impact` of a backend change also lists the web and mobile code, and the E2E/API tests, in the other repositories that call the routes it reaches. `agent-memory workspace` shows the members.
- **Impact of a whole branch** (`agent-memory impact --diff [base]`, MCP `impact` with `diff`): the symbols each changed hunk falls in (uncommitted edits too; deleted files listed), then everything they reach (callers, routes, screens, events, other repositories of the workspace) and a checklist of tests to run, as Markdown. Methods changed behind an interface count for callers of the interface.
- **Pull-request comment** (GitHub Action in this repository): add `.github/workflows/impact.yml`
  ```yaml
  name: impact
  on: pull_request
  permissions: { contents: read, pull-requests: write }
  jobs:
    impact:
      runs-on: ubuntu-latest
      steps:
        - uses: actions/checkout@v4
          with: { fetch-depth: 0 }
        - uses: trungungtoan-agilityio/Agent-Memory@main
  ```
  The comment is updated on every push (one comment per pull request) and the report is also in the job summary. Inputs: `base`, `comment`, `working-directory`, `version`.
- Links imports to files and calls to definitions: relative paths and `tsconfig` aliases (TS/JS); package paths of your module, whatever folder it lives in (Go: a package is a folder); absolute and relative modules and packages (Python, also from a sub-folder such as `backend/`).
- Skips vendored, generated and virtualenv code: `vendor/`, `.venv/`, `.dart_tool/`, `Pods/`, migrations, `*.pb.go`, `*_pb2.py`, `*.g.dart`, `*.freezed.dart`, Flutter l10n locale files, and any file whose header says `DO NOT EDIT` / `GENERATED CODE` / `@generated`.
- Incremental: only files whose content changed are parsed again.
- MCP tools: `where_is` (find code by words; camelCase is split, Vietnamese accents are ignored) and `symbol_info` (definition, members, what it uses, who uses it).

```bash
agent-memory index              # index the current working tree
agent-memory where receipt pay  # find code
agent-memory info ReceiptService
```

Indexes live in `~/.agent-memory/code/`, one per working tree.

### Many sessions, worktrees and branches at once

- **One shared worker** holds the code index of every working tree on the machine. MCP servers (one per Claude Code window, ~6 MB each) only forward code-tool calls to it; without a worker they fall back to indexing in-process (`AGENT_MEMORY_LOCAL_CODE=1` forces this).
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
agent-memory map --label                  # name features, grow the glossary (Claude API)
agent-memory feature đăng ký học
agent-memory glossary "phiếu thu = receipt, payment receipt"
```

## Implementation

agent-memory is one native binary (Rust, `crates/agent-memory`): hooks, the worker, the MCP server and the CLI. It replaced a TypeScript implementation (0.1) with the same data formats, hooks, MCP tools and CLI; existing databases and `.agentmem/` folders are read as they are.

Measured against the TypeScript version on [midday](https://github.com/midday-ai/midday) (2,027 files) on a 2-core Linux machine:

| | TypeScript 0.1 | Rust 0.2 |
|---|---|---|
| One hook | ~650 ms, ~72 MB | ~40 ms, ~2.3 MB |
| First index / re-index with no change | ~23 s / ~1.4 s | ~10 s / ~0.15 s |
| 4 Claude Code windows at once (MCP + worker) | ~541 MB | ~103 MB |
| Benchmark: right file in the top 5 (`bench/`) | 10/12 | 10/12, same ranks |

## Requirements

- Claude Code
- Claude API credentials for compression and `map --label`: `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` (without them, events are queued and everything else works)
- Nothing else at run time. To build from source: [Rust](https://rustup.rs) (stable).


**Compression needs Claude API credentials.** The worker summarises tool calls with the Claude API, using `ANTHROPIC_API_KEY` (or `ANTHROPIC_AUTH_TOKEN`) from the environment Claude Code was started in. A Claude subscription alone does not give API access. Without credentials, compression is off: tool calls are not stored, each new session is told so in one line, and `agent-memory status` says how to turn it on. The code map, the history you record, GitHub sync and team memory work either way.
## Install as a Claude Code plugin

```bash
claude plugin marketplace add trungungtoan-agilityio/Agent-Memory   # or a local clone's path
claude plugin install agent-memory@agent-memory
```

On first use `scripts/run.sh` downloads the binary for your machine from the latest GitHub release into the plugin's `bin/` (`scripts/install.sh`; `AGENT_MEMORY_VERSION=v0.2.0` pins a version). Without a release asset it builds with `cargo` when Rust is installed. Hooks never fail a session: without the binary they print a message and exit 0.

The worker starts on its own the first time a hook runs. By hand:

```bash
agent-memory start     # background worker
agent-memory status    # is it up, and counts
agent-memory stop
agent-memory context   # what a new session in this folder would get (--rings, --compare: see Settings)
agent-memory search sqlite lock
```

Open **http://127.0.0.1:37888** to browse and search the memory.

## Settings

`~/.agent-memory/settings.json` (every field optional):

```json
{
  "port": 37888,
  "model": "claude-haiku-5-5",
  "effort": "low",
  "batchSize": 10,
  "maxToolChars": 6000,
  "skipTools": ["TodoWrite", "Read", "Grep", "Glob", "LS", "ListMcpResourcesTool", "mcp__agent-memory__*"],
  "dailyTokenLimit": 2000000,
  "context": { "summaries": 5, "observations": 30, "tokenBudget": 4000, "rings": false, "relatedFeatures": 3 },
  "maxAttempts": 3,
  "neverSend": ["config/prod.*"],
  "guard": { "mode": "block-once", "impactFiles": 3 },
  "codeMap": { "aliasLanguage": "Vietnamese", "contextTokens": 1200 }
}
```

- `model` / `effort`: the compression model. The default, Claude Haiku 5.5 at `effort: "low"`, costs about 1/40 of Claude Opus 5.5; for richer summaries set `"model": "claude-sonnet-5-5"` or `"claude-opus-5-5"`.
- On models that have them (Opus, Sonnet 5.5, Fable), requests use server-side refusal fallbacks (`fallbacks: "default"`), so a declined batch is retried on a fallback model inside the same call. Haiku has none, so none are sent.
- Each batch sends only the requests the events answer (the one in force at the first event and later ones, at most 5), not every prompt of the session. Reading and searching tools (`Read`, `Grep`, `Glob`, `LS`) are skipped by default.
- `dailyTokenLimit`: compression tokens a day (input + output, `0` = no limit). When reached, events wait until the next day instead of failing; tokens used per day are kept in `~/.agent-memory/usage.json`.

### Team settings: `.agentmem/config.json`

A repository can carry the team's settings in `.agentmem/config.json` (same keys as above). For work in that repository they are laid over the defaults, then each person's own `settings.json` is laid over them:

- the person's value wins for single values (model, effort, guard mode, …);
- `neverSend` and `skipTools` add up, so nobody drops the team's secret rules by setting their own;
- `port` is ignored (it belongs to the machine).

```json
{
  "neverSend": ["fixtures/customers/**", "config/prod.*"],
  "guard": { "mode": "block-once", "impactFiles": 5 },
  "codeMap": { "aliasLanguage": "Vietnamese" },
  "model": "claude-opus-5-5",
  "effort": "low"
}
```

The worker re-reads the file when it changes; the CLI reads it on each run. Compression also follows it per repository: `model`, `effort`, `batchSize` and `maxAttempts` of the repository a batch comes from are used.

Environment: `AGENT_MEMORY_HOME` (data folder, default `~/.agent-memory`), `AGENT_MEMORY_PORT`, `AGENT_MEMORY_PROJECT` (force the project name), `AGENT_MEMORY_WORKER_CMD` (JSON array: another worker command), `ANTHROPIC_BASE_URL`.

### Session-start context by rings (experimental, off by default)

By default a new session gets the most recent memory. Picking only by the work at hand would lose related context, so `"context": { "rings": true }` shares the same `tokenBudget` between rings:

| Ring | What | Budget |
|---|---|---|
| 0 | pinned memory, open work (open work of this branch first) | pinned always; open work at most 20% |
| 1 · this work | last sessions on the current branch (with their next steps), items and observations made on it or in the features its changed files belong to | at most 40% of the rest |
| 2 · related | decisions, bugs and notes of the features next to those in the code map (imports, calls, renders, API calls, tests, either way) | at most 25% of the rest, plus what ring 1 left |
| 3 · recent | the newest sessions and observations, as without rings | everything left: at least 35% |

Nothing is shown twice. On `main`, `master` or `develop` there is no work branch, so ring 1 comes only from the features of uncommitted changes. Without a code map, ring 1 comes only from what memory has for the branch and ring 2 is empty. With nothing known, the context is the recent one. `relatedFeatures` (default 3) sets how many neighbour features make ring 2.

Try it before turning it on:

```bash
agent-memory context --rings          # what a new session here would get with rings
agent-memory context --rings --json   # with the focus (branch, features, related) and what was picked
agent-memory context --compare        # recent vs rings, replayed on the last 20 sessions
```

`--compare` rebuilds both contexts as they would have been at the start of each past session (only memory made before it) and counts the lines about what that session then worked on (its features or its branch). The files changed at the time are not known, so the replay uses the branch and today's code map: rings score a little lower there than live.

## Privacy

- **Install is pinned and verified**: the plugin installs the release matching its own version (`plugin.json`), only after checking it against the release's `SHA256SUMS`, and installs again only when the plugin is updated; otherwise it builds from source with cargo. The GitHub Action installs the release of the tag it is used at (`uses: …@v0.2.0`), else builds from source.

- **Raw data is not kept**: raw tool input/output already compressed and the prompts of ended sessions are deleted after `rawRetentionDays` (default 7, `0` = at once); the worker cleans up at start and daily. `agent-memory purge [--days N] [--all]` does it by hand (`--all`: pending events and active sessions too) and compacts the database. Lines of search output coming from secret files (`./.env:3:…` from `grep -r`) are withheld even when the command does not name the file.

- **The local worker only answers its own clients**: it listens on 127.0.0.1 and, at every start, makes a random token kept in `~/.agent-memory/worker.token` (readable by you only); hooks, MCP and the CLI send it. Requests without it, from another `Host` or `Origin`, or POSTs that are not JSON are refused, so a web page cannot write events or read memory. The viewer link with the token is printed by `agent-memory status`. Hooks can only make the worker read Claude Code's own transcripts (`~/.claude/projects/**.jsonl`).

- Anything between `<private>` and `</private>` is removed before storage; a prompt that is entirely private is not stored.
- **Secrets are redacted before anything is stored** (so they never reach the Claude API either): provider tokens (Anthropic, OpenAI, AWS, GitHub, GitLab, Stripe, Slack, Google, npm, SendGrid), JWTs, PEM private keys, passwords in connection strings and `Authorization` headers, and `NAME=value` pairs whose name says secret when the value looks like one (`process.env.X`, `${{ secrets.X }}` and code are left alone).
- **Secret files are never read into memory**: a tool call on `.env`, `.env.*`, `*.pem`, `*.key`, `id_rsa*`, `secrets/`, `credentials*.json`, `terraform.tfstate`, … (also when named in a shell command) is recorded as `[content of <path> withheld: secret file]`. `*.example` files are fine. Add globs with `neverSend` in settings.
- Tool inputs and outputs are cut to `maxToolChars`.
- The worker listens on `127.0.0.1` only. Data stays in `~/.agent-memory/agent-memory.db`, except what is sent to the Claude API for compression.

## Development

```bash
cargo fmt --check
cargo clippy --release --all-targets -- -D warnings
cargo test --release
cargo build --release && cp target/release/agent-memory bin/   # use this build in the plugin
node bench/locate.mjs <repo> bench/midday.queries.json bench/midday.glossary.yml   # search benchmark
```

Releases: push a tag `v*`; `.github/workflows/release.yml` builds Linux (x86_64, aarch64, static musl), macOS (x86_64, aarch64) and Windows (x86_64) binaries and attaches them to the GitHub release.

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for how it fits together and [docs/FEATURES.md](docs/FEATURES.md) for the feature list and what is planned.

## License

MIT
