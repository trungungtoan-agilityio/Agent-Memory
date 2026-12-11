import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";

/** Write a small project to a temp folder; returns its root and a home for indexes. */
export function makeProject(files: Record<string, string>): { root: string; home: string } {
  const base = mkdtempSync(join(tmpdir(), "agentmem-code-"));
  const root = join(base, "proj");
  for (const [path, content] of Object.entries(files)) {
    const abs = join(root, path);
    mkdirSync(dirname(abs), { recursive: true });
    writeFileSync(abs, content);
  }
  const home = join(base, "home");
  mkdirSync(home);
  return { root, home };
}

/** A tiny app with features named in English, used across code-map tests. */
export const SHOP = {
  "tsconfig.json": `{ // comment\n "compilerOptions": { "baseUrl": ".", "paths": { "@/*": ["src/*"] } } }`,
  "src/receipts/receipt.service.ts": `
import { EventBus } from "@/shared/bus";
import { formatMoney } from "../shared/money";

/** Creates and pays receipts (phiếu thu). */
export class ReceiptService {
  constructor(private bus: EventBus) {}
  createReceipt(amount: number) {
    const r = { id: 1, amount, label: formatMoney(amount) };
    this.bus.emit("receipt.created", r);
    return r;
  }
  payReceipt(id: number) {
    this.bus.emit("receipt.paid", { id });
  }
}
`,
  "src/receipts/receipt.controller.ts": `
import { ReceiptService } from "./receipt.service";
@Controller("receipts")
export class ReceiptController {
  constructor(private service: ReceiptService) {}
  @Post()
  create(body: { amount: number }) { return this.service.createReceipt(body.amount); }
  @Get(":id")
  show(id: string) { return id; }
}
`,
  "src/enrollment/enrollment.ts": `
import { EventBus } from "@/shared/bus";
export function enrollStudent(bus: EventBus, studentId: string, courseId: string) {
  bus.emit("enrollment.created", { studentId, courseId });
}
export function onReceiptPaid(bus: EventBus) {
  bus.on("receipt.paid", (e: unknown) => e);
}
`,
  "src/shared/money.ts": `export const formatMoney = (n: number) => n.toFixed(2);\n`,
  "src/shared/bus.ts": `export class EventBus { emit(_n: string, _p: unknown) {} on(_n: string, _f: (e: unknown) => void) {} }\n`,
  "src/ui/ReceiptForm.tsx": `
import { useState } from "react";
import { MoneyInput } from "./MoneyInput";
export function ReceiptForm() {
  const [v] = useState(0);
  return <form><MoneyInput value={v} /></form>;
}
`,
  "src/ui/MoneyInput.tsx": `export const MoneyInput = (p: { value: number }) => <input value={p.value} />;\n`,
  "src/server.js": `
const express = require("express");
const app = express();
app.get("/health", healthHandler);
function healthHandler(req, res) { res.send("ok"); }
`,
  "test/receipt.service.test.ts": `
import { ReceiptService } from "../src/receipts/receipt.service";
describe("ReceiptService", () => {
  it("creates a receipt", () => { new ReceiptService({} as never).createReceipt(5); });
});
`,
  "node_modules/lib/index.js": "export function shouldNotBeIndexed() {}",
};
