import { rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { foldAccents, queryWords, splitIdentifier } from "../src/code/names.js";
import { indexRepo, listSourceFiles, openIndex, readPathAliases } from "../src/code/indexer.js";
import { CodeService } from "../src/code/service.js";
import { makeProject, SHOP } from "./code-helpers.js";

describe("names", () => {
  it("splits identifiers and paths", () => {
    expect(splitIdentifier("getReceiptByID")).toEqual(["get", "receipt", "by", "id"]);
    expect(splitIdentifier("HTTPServer_v2")).toEqual(["http", "server", "v2"]);
    expect(splitIdentifier("src/ui/ReceiptForm.tsx")).toEqual(["src", "ui", "receipt", "form", "tsx"]);
  });
  it("folds Vietnamese accents", () => {
    expect(foldAccents("Phiếu thu Đăng ký")).toBe("phieu thu dang ky");
    expect(queryWords("đăng ký createUser")).toEqual(["dang", "ky", "create", "user"]);
  });
});

describe("code index", () => {
  it("lists source files, skipping node_modules", () => {
    const { root } = makeProject(SHOP);
    const files = listSourceFiles(root);
    expect(files).toContain("src/ui/ReceiptForm.tsx");
    expect(files.some((f) => f.includes("node_modules"))).toBe(false);
    expect(files).not.toContain("tsconfig.json");
  });

  it("reads tsconfig path aliases with comments", () => {
    const { root } = makeProject(SHOP);
    expect(readPathAliases(root)).toEqual({ "@/*": ["src/*"] });
  });

  it("extracts symbols, routes, events, tests and components", async () => {
    const { root, home } = makeProject(SHOP);
    const idx = openIndex(root, home);
    const report = await indexRepo(root, idx);
    expect(report.parsed).toBe(9);
    const kinds = (name: string) => idx.symbolsNamed(name).map((s) => s.kind);
    expect(kinds("ReceiptService")).toContain("class");
    expect(kinds("ReceiptService.createReceipt")).toEqual(["method"]);
    expect(kinds("ReceiptForm")).toEqual(["component"]);
    expect(kinds("MoneyInput")).toEqual(["component"]);
    expect(kinds("POST /receipts")).toEqual(["route"]);
    expect(kinds("GET /receipts/:id")).toEqual(["route"]);
    expect(kinds("GET /health")).toEqual(["route"]);
    expect(kinds("creates a receipt")).toEqual(["test"]);
    const events = idx.db.prepare("SELECT kind, target FROM edges WHERE kind IN ('emit','listen') ORDER BY target, kind").all();
    expect(events).toEqual([
      { kind: "emit", target: "enrollment.created" },
      { kind: "emit", target: "receipt.created" },
      { kind: "emit", target: "receipt.paid" },
      { kind: "listen", target: "receipt.paid" },
    ]);
    idx.close();
  });

  it("resolves imports (relative, alias, .js-less) and calls across files", async () => {
    const { root, home } = makeProject(SHOP);
    const code = new CodeService(root, home);
    await code.refresh();
    const [svc] = code.info("ReceiptService").filter((i) => i.symbol.kind === "class");
    const users = svc!.usedBy.map((u) => `${u.path}:${u.kind}`);
    expect(users).toContain("src/receipts/receipt.controller.ts:import");
    expect(users).toContain("test/receipt.service.test.ts:new");
    const [fmt] = code.info("formatMoney");
    expect(fmt!.usedBy.map((u) => u.from)).toContain("ReceiptService.createReceipt");
    const [bus] = code.info("EventBus");
    expect(bus!.usedBy.some((u) => u.path === "src/enrollment/enrollment.ts" && u.kind === "import")).toBe(true); // via @/ alias
    const [route] = code.info("POST /receipts");
    expect(route!.uses.map((u) => `${u.kind} ${u.target}`)).toContain("handles ReceiptController.create");
    const [form] = code.info("ReceiptForm");
    expect(form!.uses.some((u) => u.kind === "render" && u.target === "MoneyInput" && u.path === "src/ui/MoneyInput.tsx")).toBe(true);
    code.close();
  });

  it("finds code by words, ranking full matches and skipping tests", async () => {
    const { root, home } = makeProject(SHOP);
    const code = new CodeService(root, home);
    await code.refresh();
    const top = code.whereIs("create receipt", { limit: 3 });
    expect(top[0]!.qualname).toBe("ReceiptService.createReceipt");
    expect(code.whereIs("receipt").every((h) => !h.path.startsWith("test/"))).toBe(true);
    expect(code.whereIs("receipt", { includeTests: true }).some((h) => h.path.startsWith("test/"))).toBe(true);
    expect(code.whereIs("money input", { kinds: ["component"] })[0]!.name).toBe("MoneyInput");
    expect(code.whereIs("enroll student")[0]!.name).toBe("enrollStudent");
    expect(code.whereIs("   ")).toEqual([]);
    code.close();
  });

  it("re-indexes only changed files and drops deleted ones", async () => {
    const { root, home } = makeProject(SHOP);
    const idx = openIndex(root, home);
    await indexRepo(root, idx);
    const again = await indexRepo(root, idx);
    expect(again.parsed).toBe(0);
    writeFileSync(join(root, "src/shared/money.ts"), "export const formatMoney = (n: number) => `${n} VND`;\nexport function parseMoney(s: string) { return Number(s); }\n");
    rmSync(join(root, "src/server.js"));
    const third = await indexRepo(root, idx);
    expect(third.parsed).toBe(1);
    expect(third.removed).toBe(1);
    expect(idx.symbolsNamed("parseMoney")).toHaveLength(1);
    expect(idx.symbolsNamed("GET /health")).toHaveLength(0);
    expect(idx.whereIs("health")).toEqual([]);
    idx.close();
  });
});
