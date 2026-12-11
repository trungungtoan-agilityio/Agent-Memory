import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { describe, expect, it } from "vitest";
import { buildContext } from "../src/context/builder.js";
import { History, type ItemDraft } from "../src/history/history.js";
import { TeamFiles } from "../src/history/team.js";
import { createMcpServer } from "../src/mcp/server.js";
import { projectFor, projectLabel } from "../src/project.js";
import { makeProject } from "./code-helpers.js";
import { draft, tempStore } from "./helpers.js";

const P = "https://github.com/acme/shop";
const CTX = { summaries: 5, observations: 30, tokenBudget: 4000 };
const bug: ItemDraft = { kind: "bug", title: "Totals off by one cent", status: "open", summary: "", feature: "money", details: {}, files: [] };

describe("project identity", () => {
  it("uses the repository id in git trees and the folder name elsewhere", () => {
    const { root } = makeProject({ "a.ts": "" });
    expect(projectFor(root)).toBe("proj");
    execFileSync("git", ["init", "-q"], { cwd: root });
    execFileSync("git", ["remote", "add", "origin", "git@github.com:Acme/Shop.git"], { cwd: root });
    expect(projectFor(join(root))).toBe(P);
    expect(projectLabel(P)).toBe("acme/shop");
    expect(projectLabel("demo")).toBe("demo");
  });
});

describe("context is an index", () => {
  it("lists pinned things first, then open work, one line each", () => {
    const store = tempStore();
    store.upsertSession("s", P, "/x");
    const [o1, o2] = store.addObservations("s", P, [draft({ title: "Money is stored in đồng as integers" }), draft({ title: "Other" })]);
    const h = new History(store.db);
    const b = h.create(P, bug);
    h.create(P, { ...bug, kind: "decision", title: "Server-side PDFs", status: "accepted" });
    store.addSummary("s", P, { request: "Fix totals\nacross invoices", investigated: "", learned: "", completed: "", next_steps: "add a test" });
    store.setPinned("observation", o1!, true);

    const ctx = buildContext(store, P, CTX);
    expect(ctx).toContain('# Memory for "acme/shop"');
    const lines = ctx.split("\n");
    expect(lines.indexOf("## Pinned")).toBeLessThan(lines.indexOf("## Open work"));
    expect(ctx).toContain(`- item #${b} [bug, open] Totals off by one cent (money)`);
    expect(ctx).not.toContain("Server-side PDFs"); // decisions are not "open work"
    expect(ctx).toMatch(/- \d{4}-\d\d-\d\d Fix totals across invoices → next: add a test/);
    expect(ctx.match(new RegExp(`^- #${o1} `, "gm"))).toHaveLength(1); // pinned once, not again in recent
    expect(ctx).toMatch(new RegExp(`^- #${o2} `, "m"));
  });
});

describe("forget, restore, pin, used", () => {
  it("hides forgotten things everywhere and purges them after 30 days", () => {
    const store = tempStore();
    store.upsertSession("s", P, "/x");
    const [id] = store.addObservations("s", P, [draft({ title: "Wrong fact" })]);
    expect(store.forget("observation", id!)).toBe(true);
    expect(store.forget("observation", id!)).toBe(false);
    expect(store.searchObservations({ query: "wrong" })).toEqual([]);
    expect(store.getObservations([id!])).toEqual([]);
    expect(buildContext(store, P, CTX)).toBe("");
    expect(store.restore("observation", id!)).toBe(true);
    expect(store.searchObservations({ query: "wrong" })).toHaveLength(1);
    store.forget("observation", id!, Date.now() - 31 * 86_400_000);
    expect(store.purgeForgotten(30)).toBe(1);
    expect(store.restore("observation", id!)).toBe(false);
  });

  it("bumps item versions so a deletion reaches the team, and the higher version wins", () => {
    const { root } = makeProject({ "a.ts": "" });
    const team = new TeamFiles(root);
    team.init();
    const alice = tempStore();
    const bob = tempStore();
    const ha = new History(alice.db);
    const hb = new History(bob.db);
    const id = ha.create(P, bug, {}, 1000);
    team.exportFrom(ha, P);
    team.importInto(hb, P);
    expect(ha.get(id)!.version).toBe(1);

    alice.forget("item", id);
    expect(ha.get(id)!.version).toBe(2);
    team.exportFrom(ha, P);
    const uid = ha.get(id)!.uid;
    expect(JSON.parse(readFileSync(join(team.dir, "history", uid, "item.json"), "utf8"))).toMatchObject({ version: 2 });
    team.importInto(hb, P);
    expect(hb.list({ repoId: P })).toEqual([]); // gone for Bob too

    // Bob's clock is far ahead, but his copy is an older version: it must not win
    const b = hb.byUid(uid)!;
    bob.db.prepare("UPDATE items SET updated_at = ? WHERE id = ?").run(Date.now() + 86_400_000, b.id);
    team.exportFrom(hb, P);
    expect(JSON.parse(readFileSync(join(team.dir, "history", uid, "item.json"), "utf8")).version).toBe(2);
    expect(ha.get(id)!.deleted_at).not.toBeNull();
  });

  it("pins and forgets through MCP and records what was read", async () => {
    const store = tempStore();
    store.upsertSession("s", "proj", "/x");
    const [id] = store.addObservations("s", "proj", [draft({ title: "Keep this" })]);
    const server = createMcpServer(store, "/nonexistent", { noCode: true });
    const [a, b] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "t", version: "0" });
    await Promise.all([server.connect(a), client.connect(b)]);
    const say = async (name: string, args: Record<string, unknown>) =>
      ((await client.callTool({ name, arguments: args })) as { content: { text: string }[] }).content[0]!.text;
    expect(await say("pin", { kind: "observation", id })).toBe(`Pinned observation #${id}.`);
    expect(store.pinnedObservations("proj").map((o) => o.id)).toEqual([id]);
    await say("get_observations", { ids: [id] });
    expect(store.getObservations([id!])[0]!.used_at).toBeGreaterThan(0);
    expect(await say("forget", { kind: "observation", id })).toBe(`Forgot observation #${id}.`);
    expect(store.pinnedObservations("proj")).toEqual([]);
    expect(await say("forget", { kind: "observation", id, restore: true })).toBe(`Restored observation #${id}.`);
    expect(await say("pin", { kind: "item", id: 999 })).toBe("No item #999.");
  });
});
