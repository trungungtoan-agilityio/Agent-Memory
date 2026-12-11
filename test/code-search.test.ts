import { describe, expect, it } from "vitest";
import { indexRepo, openIndex } from "../src/code/indexer.js";
import { CodeService } from "../src/code/service.js";
import { makeProject } from "./code-helpers.js";

const ROUTER = {
  "src/trpc/routers/customers.ts": `
export const customersRouter = createTRPCRouter({
  get: protectedProcedure.input(schema).query(async ({ ctx }) => list(ctx)),
  upsert: protectedProcedure.input(schema).mutation(async ({ input }) => save(input)),
  label: "not a function",
});
const handlers = { onClick: () => 1, "on-hover": () => 2 };
`,
  "src/components/customer-create-sheet.tsx": "export function CustomerCreateSheet() { return <div />; }\n",
  "src/invoice/pdf/template.tsx": "export function InvoicePdfTemplate() { return <div />; }\n",
  "src/invoice/create-invoice.ts": "export function createInvoice() {}\n",
};

describe("object members that are functions", () => {
  it("indexes tRPC procedures and handlers as methods of their object", async () => {
    const { root, home } = makeProject(ROUTER);
    const idx = openIndex(root, home);
    await indexRepo(root, idx);
    expect(idx.symbolsNamed("customersRouter.upsert").map((s) => s.kind)).toEqual(["method"]);
    expect(idx.symbolsNamed("customersRouter.get")).toHaveLength(1);
    expect(idx.symbolsNamed("customersRouter.label")).toEqual([]);
    expect(idx.symbolsNamed("onClick")).toHaveLength(1);
    expect(idx.symbolsNamed("on-hover")).toEqual([]); // not an identifier
    idx.close();
  });

  it("re-parses everything once when the extractor changes", async () => {
    const { root, home } = makeProject(ROUTER);
    const idx = openIndex(root, home);
    await indexRepo(root, idx);
    idx.setMeta("extract_version", "0");
    expect((await indexRepo(root, idx)).parsed).toBe(4);
    expect((await indexRepo(root, idx)).parsed).toBe(0);
    const fkIndexes = idx.db.prepare("SELECT name FROM sqlite_master WHERE type = 'index' AND name IN ('idx_symbols_parent','idx_edges_from_symbol')").all();
    expect(fkIndexes).toHaveLength(2);
    idx.close();
  });
});

describe("translating a Vietnamese request", () => {
  it("turns glossary phrases into terms, keeps English words, drops Vietnamese filler", async () => {
    const { root, home } = makeProject(ROUTER);
    const code = new CodeService(root, home);
    await code.refresh();
    code.glossary.add([
      { term: "hóa đơn", code: ["invoice"] },
      { term: "tạo", code: ["create"] },
      { term: "khách hàng", code: ["customer"] },
    ]);
    expect(code.expand("tạo file PDF hóa đơn mới").terms).toEqual([[["create"]], [["file"]], [["pdf"]], [["invoice"]]]);
    expect(code.expand("tao khach hang moi").terms).toEqual([[["create"]], [["customer"]]]); // typed without accents
    expect(code.whereIs("tạo file PDF hóa đơn")[0]!.name).toBe("InvoicePdfTemplate");
    expect(code.whereIs("tạo khách hàng mới")[0]!.name).toBe("CustomerCreateSheet");
    expect(code.whereIs("đăng nhập")).toEqual([]); // nothing known: no guessing
    code.close();
  });
});
