import { describe, expect, it } from "vitest";
import { RefusalError } from "../src/compress/compressor.js";
import { Processor } from "../src/worker/processor.js";
import { createIngest } from "../src/worker/ingest.js";
import { FakeCompressor, settings, tempStore } from "./helpers.js";

function setup(over = {}) {
  const store = tempStore();
  const compressor = new FakeCompressor();
  const cfg = settings({ batchSize: 3, ...over });
  const processor = new Processor(store, compressor, cfg);
  const ingest = createIngest(store, processor, cfg);
  return { store, compressor, processor, ingest };
}

const tool = (name: string, extra = {}) => ({ session_id: "s1", cwd: "/tmp/demo", tool_name: name, tool_input: { a: 1 }, tool_response: "ok", ...extra });

describe("ingest + processor", () => {
  it("stores prompts without private parts and skips fully private ones", () => {
    const { store, ingest } = setup();
    expect(ingest.prompt({ session_id: "s1", cwd: "/x", prompt: "fix <private>pw</private> bug" }).stored).toBe(true);
    expect(ingest.prompt({ session_id: "s1", cwd: "/x", prompt: "<private>all</private>" }).stored).toBe(false);
    expect(store.promptsFor("s1").map((p) => p.text)).toEqual(["fix [private] bug"]);
  });

  it("skips configured tools", () => {
    const { store, ingest } = setup();
    expect(ingest.tool(tool("TodoWrite")).queued).toBe(false);
    expect(ingest.tool(tool("mcp__agent-memory__search")).queued).toBe(false);
    expect(ingest.tool(tool("Edit")).queued).toBe(true);
    expect(store.countPending()).toBe(1);
  });

  it("compresses in batches and writes a summary at session end", async () => {
    const { store, compressor, processor, ingest } = setup();
    ingest.prompt({ session_id: "s1", cwd: "/tmp/demo", prompt: "add a feature" });
    for (const n of ["Read", "Edit", "Bash", "Edit"]) ingest.tool(tool(n));
    ingest.sessionEnd({ session_id: "s1", cwd: "/tmp/demo" });
    await processor.kick();

    expect(compressor.observed.map((b) => b.length)).toEqual([3, 1]);
    expect(store.observationsForSession("s1")).toHaveLength(4);
    expect(store.countPending()).toBe(0);
    const [summary] = store.recentSummaries("demo", 5);
    expect(summary?.request).toBe("add a feature");
    expect(store.getSession("s1")?.status).toBe("ended");
  });

  it("retries failures, then parks them", async () => {
    const { store, compressor, processor, ingest } = setup({ maxAttempts: 2 });
    ingest.tool(tool("Edit"));
    compressor.failWith = new Error("API down");
    await processor.step();
    expect(store.countPending()).toBe(1);
    await processor.step();
    expect(store.countPending()).toBe(0);
    expect(store.stats().failed).toBe(1);
  });

  it("parks a refused batch at once", async () => {
    const { store, compressor, processor, ingest } = setup({ maxAttempts: 5 });
    ingest.tool(tool("Edit"));
    compressor.failWith = new RefusalError("declined");
    await processor.step();
    expect(store.stats().failed).toBe(1);
  });

  it("returns context for a known project at session start", async () => {
    const { processor, ingest } = setup();
    expect(ingest.sessionStart({ session_id: "s1", cwd: "/tmp/demo" }).context).toBe("");
    ingest.tool(tool("Edit"));
    ingest.sessionEnd({ session_id: "s1", cwd: "/tmp/demo" });
    await processor.kick();
    const { context } = ingest.sessionStart({ session_id: "s2", cwd: "/tmp/demo" });
    expect(context).toContain('Memory for "demo"');
    expect(context).toContain("Used Edit");
  });

  it("rejects payloads without a session id", () => {
    const { ingest } = setup();
    expect(() => ingest.tool({ tool_name: "Edit" })).toThrow();
  });
});
