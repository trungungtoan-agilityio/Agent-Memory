// How fast and how cheaply does agent-memory find the code for a request?
//   cargo build --release && node bench/locate.mjs <repo> bench/<name>.queries.json [glossary.yml]
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const [repo, queriesFile, glossaryFile] = process.argv.slice(2);
const root = resolve(repo);
const bin = new URL("../target/release/agent-memory", import.meta.url).pathname;
const { queries } = JSON.parse((await import("node:fs")).readFileSync(queriesFile, "utf8"));
const home = mkdtempSync(join(tmpdir(), "am-bench-rs-"));
const env = { ...process.env, AGENT_MEMORY_HOME: home };
const run = (...args) => execFileSync(bin, args, { cwd: root, env, encoding: "utf8", maxBuffer: 1 << 26 });
let t = Date.now();
run("index", ".");
const indexMs = Date.now() - t;
if (glossaryFile) {
  const db = readdirSync(join(home, "code")).find((f) => f.endsWith(".db") && !f.startsWith("parse-cache"));
  copyFileSync(glossaryFile, join(home, "code", db.replace(/\.db$/, ".glossary.yml")));
}
let top5 = 0, feat = 0, ms = 0;
const rows = [];
for (const q of queries) {
  const re = new RegExp(q.expect);
  t = Date.now();
  const hits = JSON.parse(run("where", q.query, "--json"));
  const feats = JSON.parse(run("feature", q.query, "--json"));
  const took = Date.now() - t;
  ms += took;
  const rank = hits.findIndex((h) => re.test(h.path)) + 1 || null;
  const fHit = feats.some((f) => [...f.files, ...f.entries.map((e) => e.path)].some((p) => re.test(p)));
  if (rank && rank <= 5) top5++;
  if (fHit) feat++;
  rows.push(`| ${q.query} | ${rank ?? "—"} | ${fHit ? "yes" : "no"} | ${took} |`);
}
console.log(`index ${indexMs} ms\n\n| Request | where_is rank | find_feature hit | ms (2 process runs) |\n|---|---|---|---|\n${rows.join("\n")}\n\nTop 5: ${top5}/${queries.length} · find_feature: ${feat}/${queries.length} · avg ${Math.round(ms / queries.length)} ms per request (both commands, process start and freshness check included)`);
