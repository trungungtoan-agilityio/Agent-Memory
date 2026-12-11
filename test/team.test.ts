import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { CodeService } from "../src/code/service.js";
import { History, type ItemDraft } from "../src/history/history.js";
import { TeamFiles } from "../src/history/team.js";
import type { FeatureSketch, Labeler } from "../src/code/labeler.js";
import { Processor } from "../src/worker/processor.js";
import { makeProject, SHOP } from "./code-helpers.js";
import { FakeCompressor, settings, tempStore } from "./helpers.js";

const REPO = "https://github.com/acme/shop";
const bug: ItemDraft = { kind: "bug", title: "Totals off by one cent", status: "open", summary: "", feature: "money", details: { symptom: "0.01" }, files: ["src/shared/money.ts"] };
const decision: ItemDraft = { kind: "decision", title: "Server-side PDFs", status: "accepted", summary: "", feature: "receipt", details: { reasons: "fonts" }, files: [] };

describe("team files", () => {
  it("writes one file per item and per step, and reads them back", () => {
    const { root } = makeProject({ "a.ts": "" });
    const team = new TeamFiles(root);
    expect(team.enabled()).toBe(false);
    team.init();
    expect(team.enabled()).toBe(true);
    expect(readFileSync(join(team.dir, "README.md"), "utf8")).toContain("Commit these files");

    const h = new History(tempStore().db);
    const id = h.create(REPO, bug, { branch: "fix/cent" }, Date.parse("2026-12-01T10:00:00Z"));
    h.update(id, { status: "fixed", note: "round after tax" }, { commit: "abc1234" }, Date.parse("2026-12-02T10:00:00Z"));
    expect(team.exportFrom(h, REPO)).toBe(1);
    expect(team.exportFrom(h, REPO)).toBe(0); // unchanged: nothing rewritten

    const uid = h.get(id)!.uid;
    expect(readdirSync(join(team.dir, "history", uid, "steps"))).toHaveLength(2);
    mkdirSync(join(team.dir, "history", "broken"));
    writeFileSync(join(team.dir, "history", "broken", "item.json"), "<<<<<<< HEAD");
    const [rec] = team.readItems();
    expect(rec).toMatchObject({ uid, status: "fixed", branch: "fix/cent", commits: ["abc1234"] });
    expect(rec!.steps.map((s) => s.status)).toEqual(["open", "fixed"]);
  });

  it("merges two people's histories: new items, newer status wins, steps united", () => {
    const { root } = makeProject({ "a.ts": "" });
    const team = new TeamFiles(root);
    team.init();
    const alice = new History(tempStore().db);
    const bob = new History(tempStore().db);

    const a1 = alice.create(REPO, bug, {}, 1000);
    team.exportFrom(alice, REPO);
    expect(team.importInto(bob, REPO)).toBe(1);
    expect(team.importInto(bob, REPO)).toBe(0);

    // Bob fixes it later; Alice adds a decision on her branch meanwhile
    const b1 = bob.byUid(alice.get(a1)!.uid)!;
    bob.update(b1.id, { status: "fixed", note: "fixed by bob" }, { branch: "fix/cent" }, 5000);
    alice.create(REPO, decision, {}, 3000);
    team.exportFrom(bob, REPO);
    team.exportFrom(alice, REPO); // alice's older copy of the bug must not overwrite bob's newer one
    expect(team.importInto(alice, REPO)).toBeGreaterThan(0);

    expect(alice.get(a1)!.status).toBe("fixed");
    expect(alice.steps(a1).map((s) => s.note)).toEqual([expect.any(String), "fixed by bob"]);
    team.importInto(bob, REPO);
    expect(bob.list({ repoId: REPO }).map((i) => i.title).sort()).toEqual(["Server-side PDFs", "Totals off by one cent"]);
  });

  it("writes items the processor saves", async () => {
    const { root } = makeProject({ "a.ts": "" });
    const team = new TeamFiles(root);
    team.init();
    const store = tempStore();
    const compressor = new FakeCompressor();
    compressor.extra = { items: [{ kind: "decision", title: "Use FTS5", status: "accepted", summary: "", details: {}, files: [] }], updates: [] };
    const processor = new Processor(store, compressor, settings(), undefined, {
      place: () => ({ repoId: REPO, root, branch: "main", commit: null }),
      featureOf: () => null,
      saved: (place, ids) => team.exportFrom(processor.history, place.repoId, ids),
    });
    store.upsertSession("s", "p", root);
    store.addRawEvent("s", "Edit", "{}", "ok");
    await processor.kick();
    expect(team.readItems().map((r) => r.title)).toEqual(["Use FTS5"]);
  });
});

describe("shared feature names and glossary", () => {
  it("uses names from .agentmem/features.json and writes labels there", async () => {
    const { root, home } = makeProject({
      ...SHOP,
      ".agentmem/features.json": JSON.stringify({ receipt: { name: "Phiếu thu", aliases: ["receipts", "thu tiền"], summary: "Thu tiền học phí" } }),
      ".agentmem/glossary.yml": "học viên: student\n",
    });
    const code = new CodeService(root, home);
    await code.refresh();
    const receipt = code.features().find((f) => f.key === "receipt")!;
    expect(receipt).toMatchObject({ name: "Phiếu thu", aliases: ["receipts", "thu tiền"] });
    expect(code.glossary.file).toBe(join(root, ".agentmem", "glossary.yml"));
    expect(code.findFeature("thu tiền")[0]!.feature.key).toBe("receipt");

    const labeler: Labeler = {
      label: async (fs: FeatureSketch[]) => ({
        features: fs.map((f) => ({ key: f.key, name: `Named ${f.key}`, aliases: [`${f.key} vi`], summary: "" })),
        glossary: [{ term: "tiền", code: ["money"] }],
      }),
    };
    await code.labelFeatures(labeler);
    const shared = JSON.parse(readFileSync(join(root, ".agentmem", "features.json"), "utf8")) as Record<string, { name: string }>;
    expect(shared.receipt!.name).toBe("Phiếu thu"); // the team's name is kept (not relabelled)
    expect(shared.enrollment!.name).toBe("Named enrollment");
    expect(readFileSync(join(root, ".agentmem", "glossary.yml"), "utf8")).toContain("tiền: money");
    expect(existsSync(join(home, "code"))).toBe(true);
    code.close();
  });
});
