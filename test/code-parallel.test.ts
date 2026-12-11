import { execFileSync } from "node:child_process";
import { cpSync, mkdtempSync, writeFileSync } from "node:fs";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { describe, expect, it } from "vitest";
import { ParseCache } from "../src/code/cache.js";
import { indexRepo, openIndex, repoKey } from "../src/code/indexer.js";
import { CodeRegistry } from "../src/code/registry.js";
import { createMcpServer } from "../src/mcp/server.js";
import { Processor } from "../src/worker/processor.js";
import { createIngest } from "../src/worker/ingest.js";
import { createWorker } from "../src/worker/server.js";
import { makeProject, SHOP } from "./code-helpers.js";
import { FakeCompressor, settings, tempStore } from "./helpers.js";

const git = (cwd: string, ...args: string[]) =>
  execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@t", ...args], { cwd, stdio: "pipe" }).toString().trim();

/** A git repo with the sample app and a second worktree on another branch. */
function repoWithWorktree() {
  const { root, home } = makeProject(SHOP);
  git(root, "init", "-q", "-b", "main");
  git(root, "add", "-A");
  git(root, "commit", "-qm", "init");
  const wt = join(mkdtempSync(join(tmpdir(), "agentmem-wt-")), "proj-feature");
  git(root, "worktree", "add", "-q", "-b", "feature", wt);
  return { root, wt, home };
}

describe("parse cache", () => {
  it("lets a second working tree index without parsing", async () => {
    const { root, home } = makeProject(SHOP);
    const copy = join(mkdtempSync(join(tmpdir(), "agentmem-copy-")), "proj");
    cpSync(root, copy, { recursive: true });
    const cache = new ParseCache(ParseCache.defaultPath(home));
    const a = openIndex(root, home);
    await indexRepo(root, a, undefined, cache);
    expect(cache.misses).toBe(9);
    const b = openIndex(copy, home);
    const r = await indexRepo(copy, b, undefined, cache);
    expect(r.parsed).toBe(9);
    expect(cache.hits).toBe(9);
    expect(b.stats()).toEqual(a.stats());
    expect(cache.prune(30)).toBe(0);
    a.close();
    b.close();
    cache.close();
  });
});

describe("worktrees and the registry", () => {
  it("gives worktrees of one clone the same repo key", () => {
    const { root, wt } = repoWithWorktree();
    expect(repoKey(wt)).toBe(repoKey(root));
    const other = makeProject({ "a.ts": "export const a = 1;\n" });
    expect(repoKey(other.root)).toBe(other.root); // not a git repo: the folder
  });

  it("serves one service per working tree and closes idle ones", async () => {
    const { root, wt, home } = repoWithWorktree();
    const reg = new CodeRegistry({ home });
    const a = reg.get(join(root, "src"))!;
    expect(reg.get(root)).toBe(a);
    const b = reg.get(wt)!;
    expect(b).not.toBe(a);
    expect(b.repo).toBe(a.repo);
    await a.refresh();
    await b.refresh();
    expect(reg.cache.hits).toBeGreaterThanOrEqual(9);
    expect(reg.list()).toHaveLength(2);
    expect(reg.closeIdle(-1)).toBe(2);
    expect(reg.get(makeProject({ "a.ts": "export const a = 1;\n" }).root)).toBeNull(); // not git: never indexed
    reg.close();
  });

  it("refuses to index a tree bigger than maxFiles", async () => {
    const { root, home } = repoWithWorktree();
    const reg = new CodeRegistry({ home, maxFiles: 3 });
    await expect(reg.get(root)!.refresh()).rejects.toThrow(/more than codeMap.maxFiles/);
    reg.close();
  });

  it("marks a watched tree dirty when a file changes", async () => {
    const { root, home } = repoWithWorktree();
    const reg = new CodeRegistry({ home, watch: true });
    const code = reg.get(root)!;
    await code.refresh();
    code.dirty = false;
    writeFileSync(join(root, "src/shared/money.ts"), "export const formatMoney = (n: number) => String(n);\nexport const zero = 0;\n");
    for (let i = 0; i < 40 && !code.dirty; i++) await new Promise((r) => setTimeout(r, 50));
    expect(code.dirty).toBe(true);
    reg.close();
  });
});

describe("parallel sessions", () => {
  function setup() {
    const { root, wt, home } = repoWithWorktree();
    const reg = new CodeRegistry({ home });
    const store = tempStore();
    const cfg = settings({ guard: { mode: "warn", impactFiles: 99 } });
    const ingest = createIngest(store, new Processor(store, new FakeCompressor(), cfg), cfg, (cwd) => reg.get(cwd));
    return { root, wt, reg, store, ingest, cfg };
  }
  const edit = (session: string, cwd: string, file: string, pid?: number) => ({
    session_id: session,
    cwd,
    _claude_pid: pid,
    tool_name: "Edit",
    tool_input: { file_path: file, old_string: "x", new_string: "y" },
    tool_response: "ok",
  });

  it("warns a session before it edits a file another worktree's session edited", async () => {
    const { root, wt, reg, ingest } = setup();
    await reg.get(root)!.refresh();
    ingest.tool(edit("session-A", root, "src/shared/money.ts"));
    const out = ingest.preTool(edit("session-B", wt, join(wt, "src/shared/money.ts"))).output;
    expect(out?.hookSpecificOutput.permissionDecisionReason).toContain("Another session (session-");
    expect(out?.hookSpecificOutput.permissionDecisionReason).toContain("branch main");
    // the same session is not warned about itself; an unrelated file is fine
    expect(ingest.preTool(edit("session-A", root, "src/shared/money.ts")).output).toBeNull();
    expect(ingest.preTool(edit("session-B", wt, "src/shared/bus.ts")).output).toBeNull();
    // after A ends, B is no longer warned
    ingest.sessionEnd({ session_id: "session-A", cwd: root });
    expect(ingest.preTool(edit("session-B", wt, "src/shared/money.ts")).output).toBeNull();
    reg.close();
  });

  it("lets a session claim a folder through MCP, and others see it", async () => {
    const { root, wt, reg, store, ingest } = setup();
    ingest.sessionStart({ session_id: "session-A", cwd: root, _claude_pid: 4242 });
    ingest.sessionStart({ session_id: "session-B", cwd: wt, _claude_pid: 5151 });
    const server = createMcpServer(store, root, { noCode: true, claudePid: 4242 });
    const [x, y] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "t", version: "0" });
    await Promise.all([server.connect(x), client.connect(y)]);
    const say = async (name: string, args: Record<string, unknown> = {}) =>
      ((await client.callTool({ name, arguments: args })) as { content: { text: string }[] }).content[0]!.text;

    expect(await say("claim", { paths: ["src/receipts/"], note: "refactoring receipts" })).toBe("Claimed src/receipts/.");
    const warned = ingest.preTool(edit("session-B", wt, join(wt, "src/receipts/receipt.service.ts"))).output;
    expect(warned?.hookSpecificOutput.permissionDecisionReason).toContain("claimed src/receipts/");
    expect(warned?.hookSpecificOutput.permissionDecisionReason).toContain("refactoring receipts");
    const who = await say("who_is_working");
    expect(who).toContain("(this session)");
    expect(who).toContain("claimed src/receipts/");
    expect(await say("claim", { paths: ["src/receipts/"], release: true })).toBe("Released 1 claim(s).");
    expect(ingest.preTool(edit("session-B", wt, join(wt, "src/receipts/receipt.service.ts"))).output).toBeNull();
    reg.close();
  });

  it("runs code tools in the worker for any working tree", async () => {
    const { root, reg, store, cfg } = setup();
    const server = createWorker(store, new Processor(store, new FakeCompressor(), cfg), cfg, (cwd) => reg.get(cwd));
    await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
    const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}/code/tool`;
    const call = async (body: unknown) => fetch(url, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
    const res = await call({ cwd: root, name: "where_is", args: { query: "create receipt" } });
    expect(((await res.json()) as { text: string }).text).toContain("ReceiptService.createReceipt");
    expect((await call({ cwd: root })).status).toBe(400);
    expect((await call({ cwd: root, name: "nope" })).status).toBe(500);
    await new Promise<void>((r) => server.close(() => r()));
    reg.close();
  });
});
