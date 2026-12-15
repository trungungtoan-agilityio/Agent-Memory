# How right are the code map's call links? (plan v5, step 6)

The TypeScript compiler is the reference: for every call in a project, `ts-reference.js` prints the declaration the type checker resolves it to (project files only). `compare.js` matches those calls (file, line, callee name) with the code map's `call`/`new` edges and reports:

- **precision**: links the code map made that point at the right declaration;
- **recall**: calls the compiler resolves that the code map linked correctly.

```sh
npm i typescript@5                      # in a scratch folder
node ts-reference.js <repo>/apps/api/tsconfig.json <repo> > ref.jsonl
# the code map's edges, as "path | line | target | target path | start | end"
q <index.db> "select f.path, e.line, e.target, coalesce(tf.path,''), coalesce(ts.start_line,0), coalesce(ts.end_line,0) from edges e join files f on f.id=e.file_id left join symbols ts on ts.id=e.target_symbol_id left join files tf on tf.id=ts.file_id where e.kind in ('call','new') and f.path like 'apps/api/%'" > ours.tsv
PREFIX=apps/api/ node compare.js ref.jsonl ours.tsv diff.json
```

## Results: midday `apps/api` (1,835 calls into the project's own code)

| | Precision | Recall |
|---|---|---|
| Before (main) | 99.8% | 70.1% |
| + top-level constants that are not exported get a symbol | 99.9% | 92.2% |
| + `await f<T>(…)` (the grammar puts `await` inside the callee) | **99.9%** | **96.4%** |

What is still not linked (66 calls) is mostly parameters and destructured locals called as functions (`next()`, `{ handler } = …`), and properties of object types. These are not worth a symbol each.

Go and Python have no reference here yet: their type checkers (`go/types`, a Python one) are not installed on the build machine.
