import { readFileSync } from "node:fs";
import type Anthropic from "@anthropic-ai/sdk";
import { describe, expect, it } from "vitest";
import { folderKey, groupFiles, singular } from "../src/code/features.js";
import { Glossary } from "../src/code/glossary.js";
import { ClaudeLabeler, type FeatureSketch, type Labeler } from "../src/code/labeler.js";
import { CodeService } from "../src/code/service.js";
import { Processor } from "../src/worker/processor.js";
import { createIngest } from "../src/worker/ingest.js";
import { makeProject, SHOP } from "./code-helpers.js";
import { FakeCompressor, settings, tempStore } from "./helpers.js";

describe("feature grouping", () => {
  it("uses the first non-generic folder, singular", () => {
    expect(singular("receipts")).toBe("receipt");
    expect(singular("categories")).toBe("category");
    expect(singular("status")).toBe("status");
    expect(folderKey("src/receipts/receipt.service.ts")).toBe("receipt");
    expect(folderKey("src/components/ui/Button.tsx")).toBeNull();
    expect(folderKey("src/modules/student-enrollments/x.ts")).toBe("student-enrollment");
    expect(folderKey("sample/01-cats-app/src/cats.ts")).toBe("cat-app");
  });

  it("puts layer-organised files with their domain by file name", () => {
    const groups = groupFiles([
      "src/receipts/receipt.service.ts",
      "src/components/ReceiptForm.tsx",
      "src/hooks/useReceipt.ts",
      "src/services/invoice.service.ts",
      "src/controllers/invoice.controller.ts",
      "src/utils/date.ts",
    ]);
    expect(groups.get("receipt")?.sort()).toEqual(["src/components/ReceiptForm.tsx", "src/hooks/useReceipt.ts", "src/receipts/receipt.service.ts"]);
    expect(groups.get("invoice")?.length).toBe(2);
  });
});

describe("glossary", () => {
  it("reads, merges, matches without accents and saves", () => {
    const { root } = makeProject({ "g.yml": "# comment\nphiếu thu: receipt, payment receipt\nđăng ký học: [enrollment, enroll]  # note\nbroken line\n" });
    const g = new Glossary(`${root}/g.yml`);
    expect(g.all().map((e) => e.term)).toEqual(["đăng ký học", "phiếu thu"]);
    expect(g.matches("tìm PHIEU THU tháng này").map((e) => e.code)).toEqual([["receipt", "payment receipt"]]);
    expect(g.matches("phiếu")).toEqual([]);
    expect(g.add([{ term: "Phiếu thu", code: ["receipt", "cash in"] }])).toBe(1);
    expect(readFileSync(`${root}/g.yml`, "utf8")).toContain("phiếu thu: receipt, payment receipt, cash in");
  });

  it("prefers a team glossary inside the repo", () => {
    const { root } = makeProject({ ".agentmem/glossary.yml": "x: y\n" });
    expect(Glossary.locate(root, "/home/a/code/r-1.db")).toBe(`${root}/.agentmem/glossary.yml`);
    expect(Glossary.locate("/nope", "/home/a/code/r-1.db")).toBe("/home/a/code/r-1.glossary.yml");
  });
});

class FakeLabeler implements Labeler {
  seen: FeatureSketch[][] = [];
  async label(features: FeatureSketch[]) {
    this.seen.push(features);
    return {
      features: features.map((f) =>
        f.key === "receipt"
          ? { key: f.key, name: "Receipts", aliases: ["phiếu thu", "biên lai"], summary: "Tạo và thu tiền phiếu thu." }
          : f.key === "enrollment"
            ? { key: f.key, name: "Course enrollment", aliases: ["đăng ký học"], summary: "Đăng ký học viên vào khoá học." }
            : { key: f.key, name: f.key, aliases: [], summary: "" },
      ),
      glossary: [{ term: "học viên", code: ["student"] }],
    };
  }
}

describe("code map with Vietnamese words", () => {
  async function service() {
    const { root, home } = makeProject(SHOP);
    const code = new CodeService(root, home);
    await code.refresh();
    return code;
  }

  it("groups the sample app into features", async () => {
    const code = await service();
    const keys = code.features().map((f) => f.key);
    expect(keys).toEqual(expect.arrayContaining(["receipt", "enrollment", "shared"]));
    const receipt = code.features().find((f) => f.key === "receipt")!;
    const detail = code.featureDetail(receipt.id)!;
    expect(detail.files).toEqual(expect.arrayContaining(["src/receipts/receipt.service.ts", "src/ui/ReceiptForm.tsx"]));
    expect(detail.tests).toEqual(["test/receipt.service.test.ts"]);
    expect(detail.entries.map((e) => e.qualname)).toEqual(expect.arrayContaining(["POST /receipts", "ReceiptService"]));
    expect(detail.events.map((e) => `${e.kind} ${e.target}`)).toEqual(["emit receipt.created", "emit receipt.paid"]);
    code.close();
  });

  it("finds code from Vietnamese words after labelling", async () => {
    const code = await service();
    expect(code.whereIs("biên lai")).toEqual([]); // nothing in the code says "bien lai"
    const labeler = new FakeLabeler();
    const r = await code.labelFeatures(labeler);
    expect(r.labeled).toBe(code.features().length);
    expect(r.glossaryAdded).toBe(1);
    expect((await code.labelFeatures(labeler)).labeled).toBe(0); // only unlabelled ones next time

    expect(code.whereIs("biên lai")[0]?.path).toMatch(/receipt/i);
    const hits = code.whereIs("phiếu thu");
    expect(hits[0]!.path).toMatch(/receipt/i);
    // with "tạo" → create in the glossary, the method ranks first
    code.glossary.add([{ term: "tạo", code: ["create"] }]);
    expect(code.whereIs("tạo phiếu thu")[0]!.qualname).toBe("ReceiptService.createReceipt");
    const [feature] = code.findFeature("đăng ký học");
    expect(feature!.feature.name).toBe("Course enrollment");
    expect(feature!.files).toContain("src/enrollment/enrollment.ts");
    expect(code.featureMap()).toContain("Receipts (phiếu thu, biên lai)");
    code.close();
  });

  it("uses a glossary entry added by hand", async () => {
    const code = await service();
    code.glossary.add([{ term: "ghi danh", code: ["enroll student"] }]);
    expect(code.whereIs("ghi danh")[0]!.name).toBe("enrollStudent");
    code.close();
  });

  it("adds the feature map to SessionStart once indexed", async () => {
    const code = await service();
    const store = tempStore();
    const cfg = settings();
    const ingest = createIngest(store, new Processor(store, new FakeCompressor(), cfg), cfg, () => code);
    const { context } = ingest.sessionStart({ session_id: "s", cwd: code.root });
    expect(context).toContain("# Code map of this repository");
    expect(context).toContain("find_feature");
    expect(context).toMatch(/Receipt — \d+ files/);
    code.close();
  });
});

describe("ClaudeLabeler", () => {
  it("sends one structured request and drops unknown keys", async () => {
    const calls: Record<string, unknown>[] = [];
    const client = {
      beta: {
        messages: {
          parse: async (p: Record<string, unknown>) => {
            calls.push(p);
            return {
              stop_reason: "end_turn",
              parsed_output: {
                features: [
                  { key: "receipt", name: "Receipts", aliases: ["phiếu thu"], summary: "s" },
                  { key: "invented", name: "X", aliases: [], summary: "" },
                ],
                glossary: [{ term: "phiếu thu", code: ["receipt"] }, { term: " ", code: ["x"] }],
              },
            };
          },
        },
      },
    } as unknown as Anthropic;
    const l = new ClaudeLabeler({ model: "claude-opus-5-5", effort: "low", aliasLanguage: "Vietnamese" }, client);
    const out = await l.label([{ key: "receipt", paths: ["src/receipts/a.ts"], symbols: ["ReceiptService"], routes: [], events: [] }]);
    expect(out.features.map((f) => f.key)).toEqual(["receipt"]);
    expect(out.glossary).toEqual([{ term: "phiếu thu", code: ["receipt"] }]);
    expect(String(calls[0]!.system)).toContain("Vietnamese");
    expect(calls[0]!.fallbacks).toBe("default");
  });
});

