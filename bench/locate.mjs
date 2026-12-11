// Benchmark: how fast and how cheaply can an agent find the code for a request?
//   node --no-warnings bench/locate.mjs <repo> bench/<name>.queries.json [glossary.yml]
// Compares the usual first move (grep -ril <english word>) with agent-memory's
// where_is / find_feature, with and without a glossary. Tokens ≈ characters / 4.
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const [repo, queriesFile, glossaryFile] = process.argv.slice(2);
const root = resolve(repo);
const dist = new URL("../dist/", import.meta.url).pathname;
const { CodeService } = await import(join(dist, "code/service.js"));
const { formatHits, formatFeatures } = await import(join(dist, "code/service.js"));
const { queries } = JSON.parse(readFileSync(queriesFile, "utf8"));
const tok = (s) => Math.ceil(s.length / 4);
const SRC = /\.(ts|tsx|js|jsx|mjs|cjs)$/;

function grep(word) {
  let out = "";
  try {
    out = execFileSync("git", ["grep", "-liI", word], { cwd: root, encoding: "utf8", maxBuffer: 1 << 26 });
  } catch {
    // no match: git grep exits 1
  }
  return out.split("\n").filter((f) => SRC.test(f));
}

const firstRank = (paths, re) => {
  const i = paths.findIndex((p) => re.test(p));
  return i < 0 ? null : i + 1;
};

async function run(withGlossary) {
  const home = mkdtempSync(join(tmpdir(), "am-bench-"));
  const code = new CodeService(root, home);
  const t0 = Date.now();
  await code.refresh();
  const indexMs = Date.now() - t0;
  if (withGlossary) {
    mkdirSync(join(home, "code"), { recursive: true });
    copyFileSync(glossaryFile, code.glossary.file);
    code.glossary.reload();
  }
  const rows = [];
  for (const q of queries) {
    const re = new RegExp(q.expect);
    // baseline: grep for the English word, read files in the order listed
    const files = grep(q.grep);
    const gRank = firstRank(files, re);
    const listTokens = tok(files.join("\n"));
    const readTokens = files.slice(0, gRank ?? files.length).reduce((a, f) => a + Math.ceil(statSync(join(root, f)).size / 4), 0);
    // agent-memory
    const t = Date.now();
    const hits = code.whereIs(q.query, { limit: 15 });
    const whereText = formatHits(hits);
    const feats = code.findFeature(q.query, 3);
    const featText = formatFeatures(feats);
    const ms = Date.now() - t;
    const aRank = firstRank(hits.map((h) => h.path), re);
    const fHit = feats.some((f) => [...f.files, ...f.entries.map((e) => e.path)].some((p) => re.test(p)));
    rows.push({ q, grepFiles: files.length, gRank, listTokens, readTokens, aRank, whereTokens: tok(whereText), featTokens: tok(featText), fHit, ms });
  }
  code.close();
  return { indexMs, rows };
}

const plain = await run(false);
const gloss = glossaryFile ? await run(true) : null;

const fmt = (r) => (r == null ? "—" : String(r));
const lines = [];
lines.push(`Repository: ${root} · index ${Math.round(plain.indexMs / 1000)} s`, "");
lines.push("| Request | grep word → files | first relevant at | tokens to list + read until found | where_is rank (no glossary) | where_is rank (glossary) | find_feature hit (glossary) | tokens where_is + find_feature | ms |");
lines.push("|---|---|---|---|---|---|---|---|---|");
for (let i = 0; i < queries.length; i++) {
  const p = plain.rows[i];
  const g = gloss?.rows[i] ?? p;
  lines.push(
    `| ${p.q.query} | \`${p.q.grep}\` → ${p.grepFiles} | ${fmt(p.gRank)} | ${(p.listTokens + p.readTokens).toLocaleString("en")} | ${fmt(p.aRank)} | ${fmt(g.aRank)} | ${g.fHit ? "yes" : "no"} | ${(g.whereTokens + g.featTokens).toLocaleString("en")} | ${g.ms} |`,
  );
}
const at = (rows, k, key) => rows.filter((r) => r[key] != null && r[key] <= k).length;
const sum = (rows, f) => rows.reduce((a, r) => a + f(r), 0);
const G = gloss?.rows ?? plain.rows;
lines.push("", `Found in top 5: grep ${at(plain.rows, 5, "gRank")}/${queries.length} · where_is without glossary ${at(plain.rows, 5, "aRank")}/${queries.length} · where_is with glossary ${at(G, 5, "aRank")}/${queries.length} · find_feature with glossary ${G.filter((r) => r.fHit).length}/${queries.length}`);
lines.push(`Tokens (all requests): grep list + reading until the first relevant file ${sum(plain.rows, (r) => r.listTokens + r.readTokens).toLocaleString("en")} · where_is + find_feature ${sum(G, (r) => r.whereTokens + r.featTokens).toLocaleString("en")}`);
console.log(lines.join("\n"));
