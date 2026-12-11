# Benchmarks

`locate.mjs` measures how an agent finds the code for a request:

- **grep** — the usual first move: `git grep -li <English word>`, then reading files in the order listed until a relevant one. Tokens = the file list + the files read (characters / 4).
- **agent-memory** — `where_is` (top 15) and `find_feature` (top 3) for the request as the team says it, without and with a glossary.

```bash
npm run build
node --no-warnings bench/locate.mjs <repo> bench/midday.queries.json bench/midday.glossary.yml
```

`midday.*`: [midday-ai/midday](https://github.com/midday-ai/midday) (2,027 TS/JS files), 12 requests in Vietnamese product words. The glossary was written by hand to stand for what `map --label` and the team would add. Last result: `midday.result.md`.
