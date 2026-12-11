import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { checkEdit, definedNames, similarTo } from "../src/code/guard.js";
import { formatImpact, impactOf, resolveTargets } from "../src/code/impact.js";
import { CodeService } from "../src/code/service.js";
import { Processor } from "../src/worker/processor.js";
import { createIngest } from "../src/worker/ingest.js";
import { makeProject, SHOP } from "./code-helpers.js";
import { FakeCompressor, settings, tempStore } from "./helpers.js";

async function service() {
  const { root, home } = makeProject(SHOP);
  const code = new CodeService(root, home);
  await code.refresh();
  return code;
}

describe("impact", () => {
  it("follows callers to routes and finds the tests", async () => {
    const code = await service();
    const r = impactOf(code.index, resolveTargets(code.index, "formatMoney"));
    expect(r.direct.map((p) => `${p.symbol}:${p.kind}`)).toEqual(expect.arrayContaining(["ReceiptService.createReceipt:call", "(file):import"]));
    expect(r.indirect.map((p) => p.symbol)).toContain("ReceiptController.create");
    expect(r.routes.map((x) => x.route)).toEqual(["POST /receipts"]);
    expect(r.tests).toEqual(["test/receipt.service.test.ts"]);
    expect(r.files).toEqual(["src/receipts/receipt.controller.ts", "src/receipts/receipt.service.ts"]);
    expect(formatImpact(r)).toContain("Tests to run:");
    code.close();
  });

  it("shows the other side of events", async () => {
    const code = await service();
    const r = impactOf(code.index, resolveTargets(code.index, "ReceiptService.payReceipt"));
    const paid = r.events.find((e) => e.event === "receipt.paid")!;
    expect(paid.role).toBe("emits");
    expect(paid.others.map((o) => o.path)).toEqual(["src/enrollment/enrollment.ts"]);
    expect(r.files).toContain("src/enrollment/enrollment.ts");
    code.close();
  });

  it("lists UI that renders a component, and works on a file path", async () => {
    const code = await service();
    const r = impactOf(code.index, resolveTargets(code.index, "MoneyInput"));
    expect(r.ui.map((p) => `${p.path}:${p.kind}`)).toContain("src/ui/ReceiptForm.tsx:render");
    const byFile = impactOf(code.index, resolveTargets(code.index, "src/shared/money.ts"));
    expect(byFile.files).toContain("src/receipts/receipt.service.ts");
    expect(resolveTargets(code.index, "nope")).toEqual([]);
    expect(formatImpact(impactOf(code.index, []))).toContain("No such symbol");
    code.close();
  });
});

describe("edit guard", () => {
  it("blocks once by default", () => {
    expect(settings().guard).toEqual({ mode: "block-once", impactFiles: 3 });
  });

  it("finds names a piece of code defines", () => {
    expect(
      definedNames(`export async function createInvoice(a) {}\nconst sumLines = (x: number[]) => 0;\nexport default class InvoiceService {}\nlet z = 1;\nconst fmt = function () {};`),
    ).toEqual(["createInvoice", "sumLines", "fmt", "InvoiceService"]);
  });

  it("finds similar existing code", async () => {
    const code = await service();
    expect(similarTo(code, "createReceipt", "src/billing/new.ts").map((h) => h.qualname)).toContain("ReceiptService.createReceipt");
    expect(similarTo(code, "receiptCreate").map((h) => h.name)).toContain("createReceipt");
    expect(similarTo(code, "makeInvoice")).toEqual([]);
    code.close();
  });

  it("warns when an edit touches code with listeners or many users", async () => {
    const code = await service();
    const file = join(code.root, "src/receipts/receipt.service.ts");
    const old = 'this.bus.emit("receipt.paid", { id });';
    expect(readFileSync(file, "utf8")).toContain(old);
    const input = { file_path: file, old_string: old, new_string: 'this.bus.emit("receipt.paid", { id, at: Date.now() });' };
    const d = checkEdit(code, "Edit", input, code.root, { mode: "warn", impactFiles: 3 }, new Set());
    expect(d?.decision).toBe("allow");
    expect(d?.message).toContain("ReceiptService.payReceipt");
    expect(d?.message).toContain("receipt.paid (1 listeners)");
    code.close();
  });

  it("blocks once, then lets the same edit through", async () => {
    const code = await service();
    const input = { file_path: "src/billing/receipts.ts", content: "export function createReceipt(n: number) { return n; }\n" };
    const warned = new Set<string>();
    const cfg = { mode: "block-once" as const, impactFiles: 3 };
    const first = checkEdit(code, "Write", input, code.root, cfg, warned);
    expect(first?.decision).toBe("deny");
    expect(first?.message).toContain("ReceiptService.createReceipt (src/receipts/receipt.service.ts:8)");
    expect(checkEdit(code, "Write", input, code.root, cfg, warned)?.decision).toBe("allow");
    expect(checkEdit(code, "Write", input, code.root, { mode: "off", impactFiles: 3 }, new Set())).toBeNull();
    expect(checkEdit(code, "Write", { file_path: "/elsewhere/x.ts", content: input.content }, code.root, cfg, new Set())).toBeNull();
    code.close();
  });

  it("answers the PreToolUse hook in Claude Code's format", async () => {
    const code = await service();
    const store = tempStore();
    const cfg = settings({ guard: { mode: "warn", impactFiles: 3 } });
    const ingest = createIngest(store, new Processor(store, new FakeCompressor(), cfg), cfg, () => code);
    const base = { session_id: "s", cwd: code.root };
    expect(ingest.preTool({ ...base, tool_name: "Bash", tool_input: { command: "ls" } }).output).toBeNull();
    expect(ingest.preTool({ ...base, tool_name: "Write", tool_input: { file_path: "src/x.ts", content: "export const a = 1;\n" } }).output).toBeNull();
    const { output } = ingest.preTool({
      ...base,
      tool_name: "Write",
      tool_input: { file_path: "src/billing/receipts.ts", content: "export function createReceipt() {}\n" },
    });
    expect(output?.hookSpecificOutput).toMatchObject({ hookEventName: "PreToolUse", permissionDecision: "allow" });
    expect(output?.hookSpecificOutput.additionalContext).toContain("looks like existing code");
    code.close();
  });
});
