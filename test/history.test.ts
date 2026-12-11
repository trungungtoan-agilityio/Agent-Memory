import { execFileSync } from "node:child_process";
import { appendFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { gitTopLevel, repoId } from "../src/code/git.js";
import { CodeService } from "../src/code/service.js";
import { runCodeTool } from "../src/code/tools.js";
import { mergedFrom, readCommits, syncRepo } from "../src/history/git-sync.js";
import { exportMarkdown, formatItems, History } from "../src/history/history.js";
import { readAssistantText } from "../src/history/transcript.js";
import { Processor } from "../src/worker/processor.js";
import { createIngest } from "../src/worker/ingest.js";
import { makeProject, SHOP } from "./code-helpers.js";
import { FakeCompressor, settings, tempStore } from "./helpers.js";

const git = (cwd: string, ...args: string[]) =>
  execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd, stdio: "pipe" }).toString().trim();

function gitProject() {
  const { root, home } = makeProject(SHOP);
  git(root, "init", "-q", "-b", "main");
  git(root, "add", "-A");
  git(root, "commit", "-qm", "init");
  git(root, "remote", "add", "origin", "https://user:secret@github.com/Acme/Shop.git");
  return { root, home };
}

describe("git", () => {
  it("names a repository by its origin URL without credentials", () => {
    const { root } = gitProject();
    expect(repoId(root)).toBe("https://github.com/acme/shop");
  });

  it("reads what a commit merged", () => {
    expect(mergedFrom("Merge pull request #12 from acme/feat/receipts-pdf")).toEqual({ pr: 12, branch: "feat/receipts-pdf" });
    expect(mergedFrom("Merge branch 'fix/42-rounding'")).toEqual({ pr: null, branch: "fix/42-rounding" });
    expect(mergedFrom("Add receipt PDF export (#13)")).toEqual({ pr: 13, branch: null });
    expect(mergedFrom("plain commit")).toEqual({ pr: null, branch: null });
  });

  it("marks features merged and bugs fixed when their branch is merged", () => {
    const { root } = gitProject();
    const store = tempStore();
    const h = new History(store.db);
    const id = repoId(root);
    const feat = h.create(id, { kind: "feature", title: "Receipt PDF", status: "in_progress", summary: "", feature: "receipt", details: {}, files: [] }, { branch: "feat/pdf" });
    const bug = h.create(id, { kind: "bug", title: "Rounding", status: "fixing", summary: "", feature: "receipt", details: { symptom: "0.1+0.2" }, files: [] }, { branch: "feat/pdf" });
    const other = h.create(id, { kind: "feature", title: "Other", status: "in_progress", summary: "", feature: null, details: {}, files: [] }, { branch: "feat/other" });

    git(root, "checkout", "-qb", "feat/pdf");
    writeFileSync(join(root, "src/receipts/pdf.ts"), "export function receiptPdf() {}\n");
    git(root, "add", "-A");
    git(root, "commit", "-qm", "Add receipt PDF");
    git(root, "checkout", "-q", "main");
    git(root, "merge", "--no-ff", "-q", "feat/pdf", "-m", "Merge branch 'feat/pdf'");

    const commits = readCommits(root, 0);
    expect(commits.at(-1)).toMatchObject({ mergedBranch: "feat/pdf", files: ["src/receipts/pdf.ts"] });
    const r = syncRepo(h, root);
    expect(r).toEqual({ added: 2, merged: 2, changed: [feat, bug] });
    expect(h.get(feat)!.status).toBe("merged");
    expect(h.get(feat)!.commits).toHaveLength(1);
    expect(h.get(bug)!.status).toBe("fixed");
    expect(h.get(other)!.status).toBe("in_progress");
    expect(syncRepo(h, root)).toEqual({ added: 0, merged: 0, changed: [] }); // nothing new
    expect(h.steps(feat).map((s) => s.status)).toEqual(["in_progress", "merged"]);
    expect(h.commitsTouching(id, ["src/receipts/pdf.ts"])[0]!.subject).toBe("Merge branch 'feat/pdf'");
  });
});

describe("transcript", () => {
  it("reads only new assistant text, whole lines only", () => {
    const { root } = makeProject({ "t.jsonl": "" });
    const file = join(root, "t.jsonl");
    const say = (text: string) => JSON.stringify({ type: "assistant", message: { content: [{ type: "text", text }, { type: "tool_use", name: "Edit" }] } });
    appendFileSync(file, `${JSON.stringify({ type: "user", message: { content: "hi" } })}\n${say("I will use SQLite FTS5 rather than Postgres because it needs no server.")}\n${say("ok")}\n`);
    const first = readAssistantText(file, 0);
    expect(first.texts).toEqual(["I will use SQLite FTS5 rather than Postgres because it needs no server."]);
    appendFileSync(file, say("Found the cause: rounding happened before tax was added, so totals were off by one cent.").slice(0, 30));
    expect(readAssistantText(file, first.offset)).toEqual({ texts: [], offset: first.offset }); // half a line: wait
    appendFileSync(file, `${say("Found the cause: rounding happened before tax was added.").slice(30)}\n`);
    expect(readAssistantText(file, first.offset).texts).toHaveLength(1);
    expect(readAssistantText(join(root, "missing.jsonl"), 5)).toEqual({ texts: [], offset: 5 });
  });
});

describe("history from sessions", () => {
  async function setup() {
    const { root, home } = gitProject();
    git(root, "checkout", "-qb", "feat/pdf");
    const code = new CodeService(root, home);
    await code.refresh();
    const store = tempStore();
    const cfg = settings({ batchSize: 50 });
    const compressor = new FakeCompressor();
    const processor = new Processor(store, compressor, cfg, undefined, {
      place: (s) => (s.root && s.repo_id ? { repoId: s.repo_id, root: s.root, branch: "feat/pdf", commit: "abc1234" } : null),
      featureOf: (_root, files) => code.featureOf(files),
    });
    const ingest = createIngest(store, processor, cfg, () => code);
    return { root, code, store, compressor, processor, ingest };
  }

  it("creates items with feature, branch and commit, then records steps", async () => {
    const { root, code, store, compressor, processor, ingest } = await setup();
    ingest.sessionStart({ session_id: "s1", cwd: root });
    ingest.tool({ session_id: "s1", cwd: root, tool_name: "Edit", tool_input: { file_path: "src/receipts/receipt.service.ts" }, tool_response: "ok" });
    compressor.extra = {
      items: [
        {
          kind: "decision",
          title: "Render PDFs on the server",
          status: "accepted",
          summary: "PDFs are made by the API, not the browser",
          details: { context: "receipts must look the same everywhere", reasons: "fonts", alternatives: "jsPDF in the browser: inconsistent fonts" },
          files: ["src/receipts/receipt.service.ts"],
        },
        { kind: "bug", title: "Totals off by one cent", status: "open", summary: "", details: { symptom: "0.01 difference" }, files: ["src/shared/money.ts"] },
      ],
      updates: [],
    };
    await processor.kick();
    const h = processor.history;
    const [bug, decision] = h.list({ repoId: repoId(root) });
    expect(decision).toMatchObject({ kind: "decision", feature: "receipt", branch: "feat/pdf", commits: ["abc1234"] });
    expect(bug).toMatchObject({ kind: "bug", status: "open", feature: "money" });
    expect(store.observationsForSession("s1")).toHaveLength(1);
    expect((store.db.prepare("SELECT branch, commit_sha FROM observations").get() as Record<string, string>).branch).toBe("feat/pdf");

    // next batch: the open bug is offered and fixed
    compressor.extra = { items: [], updates: [{ id: bug!.id, status: "fixed", note: "round after tax" }] };
    ingest.tool({ session_id: "s1", cwd: root, tool_name: "Edit", tool_input: { file_path: "src/shared/money.ts" }, tool_response: "ok" });
    await processor.kick();
    expect(compressor.openSeen.at(-1)!.map((i) => i.title)).toContain("Totals off by one cent");
    expect(h.get(bug!.id)!.status).toBe("fixed");
    expect(formatItems([h.get(bug!.id)!], h, true)).toContain("→ fixed round after tax");

    // find_feature shows the history of the feature it finds
    const text = await runCodeTool(code, "find_feature", { query: "receipt" }, {
      history: (_c, keys) => formatItems(keys.flatMap((k) => h.list({ repoId: repoId(root), feature: k }))),
    });
    expect(text).toContain("# History of these features");
    expect(text).toContain("Render PDFs on the server");
    expect(text).toContain("Alternatives: jsPDF in the browser");

    const md = exportMarkdown(h, repoId(root));
    expect(md["DECISIONS.md"]).toContain("### #");
    expect(md["BUGS.md"]).toContain("Totals off by one cent");
    expect(h.list({ repoId: repoId(root), query: "cent" })).toHaveLength(1);
    code.close();
  });

  it("queues Claude's own words from the transcript at Stop", async () => {
    const { root, store, ingest, code } = await setup();
    const file = join(root, "transcript.jsonl");
    writeFileSync(file, `${JSON.stringify({ type: "assistant", message: { content: [{ type: "text", text: "Decided to keep receipts immutable; corrections create a new receipt." }] } })}\n`);
    expect(ingest.stop({ session_id: "s2", cwd: root, transcript_path: file })).toEqual({ read: 1 });
    expect(ingest.stop({ session_id: "s2", cwd: root, transcript_path: file })).toEqual({ read: 0 });
    const ev = store.pendingEvents("s2", 10).find((e) => e.tool_name === "assistant");
    expect(ev?.output).toContain("immutable");
    expect(gitTopLevel(root)).toBe(code.root);
    code.close();
  });
});
