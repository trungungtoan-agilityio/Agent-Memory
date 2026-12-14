# Go and Python on public repositories (2026-12-11)

`agent-memory index` from scratch (no parse cache), release build, 2-core Linux machine.

| Repository | Language | Files | Symbols | Routes | Index time |
|---|---|---|---|---|---|
| [go-shiori/shiori](https://github.com/go-shiori/shiori) | Go (+ a TS client) | 213 | 2,742 | 49 | 1.4 s |
| [fastapi/full-stack-fastapi-template](https://github.com/fastapi/full-stack-fastapi-template) | Python + TS | 151 | 935 | 23 | 0.3 s |
| [saleor/saleor](https://github.com/saleor/saleor) | Python (Django, GraphQL) | 2,905 | 29,999 | 5 | 14–22 s |

Import linking:

| | Linked |
|---|---|
| shiori: imports of the module's own packages | 194 / 194 |
| saleor: relative imports (`from ..core import x`) | 24,616 / 24,625 (the rest point into skipped `migrations/`) |
| saleor: absolute imports of `saleor.*` | 86 / 87 |

Examples:

- shiori `agent-memory where update bookmark` → `BookmarksDomain.UpdateBookmark` first (68 ms).
- shiori `agent-memory impact UpdateBookmark` → 3 handlers, 4 routes (`PUT /api/v1/bookmarks/{id}`, …) through `ToHTTPHandler(deps, api_v1.HandleUpdateBookmark, …)`, and `internal/domains/bookmarks_test.go`.
- saleor `agent-memory where complete checkout` → `CheckoutComplete` (205 ms).
- fastapi template `agent-memory where create item` → `ItemCreate`, `crud.create_item`, the `create_item` route handler.

Found and fixed during the pilot: `@mock.patch("pkg.name")` was read as a `PATCH` route (1,090 false routes in saleor); a route path must now start with `/`.

Known limits: GraphQL resolvers are not routes yet (see the API-contract step); calls are linked by name, so a function and a method with the same name in one file can be confused.

## Requests and routes (P1.3)

| Repository | Requests found | Linked to a route in the repo | Next.js pages |
|---|---|---|---|
| midday (Next.js + tRPC + OpenAPI-Hono, 2,027 files, 7.9 s) | 43 | 4 | 93 |

Most of midday's requests go to outside APIs (GitHub, banking providers, fonts) and are rightly left unlinked; its own API is called through tRPC and declared with `createRoute()`, which the API-contract step will read.

## Dart / Flutter (P1.4)

| Repository | Files | Symbols | Tests | Index time |
|---|---|---|---|---|
| [lichess-org/mobile](https://github.com/lichess-org/mobile) | 773 | 13,708 | 2,285 | 8.7 s |

- `package:lichess_mobile/…` imports linked: 5,341 / 5,345.
- Before skipping generated localization files (`lib/l10n/l10n_<locale>.dart`, ~50 languages × ~2,250 getters) the index had 135k symbols; after: 13.7k.
- `agent-memory impact BoardEditorScreen` → 8 direct uses, 7 indirect, 8 test files.

## API contracts (P1.6)

| Repository | What | Found | Linked |
|---|---|---|---|
| midday | tRPC procedures / client calls | 253 / 787 | 778 of 787 calls |
| midday | OpenAPI `createRoute` routes | ~160 | — |
| saleor | GraphQL fields (graphene) / documents in tests | 448 / 1,464 | 1,440 of 1,464 |

`agent-memory impact CheckoutComplete` (saleor) → `GQL checkoutComplete` and the test files whose GraphQL documents call it (0.5 s).

## Environment variables and infra (P1.11)

| Repository | Env reads in code | Linked to a definition | Infra symbols |
|---|---|---|---|
| midday | 510 | 388 | 278 env, 20 CI jobs, 1 compose service |
| saleor | 275 | 59 (its `.env.example` lists few) | 70 env, 34 CI jobs, 10 compose services |
