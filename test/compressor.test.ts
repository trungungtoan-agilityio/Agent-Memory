import type Anthropic from "@anthropic-ai/sdk";
import { describe, expect, it } from "vitest";
import { ClaudeCompressor, RefusalError } from "../src/compress/compressor.js";
import type { RawEvent } from "../src/types.js";

function fakeClient(response: Record<string, unknown>) {
  const calls: Record<string, unknown>[] = [];
  const client = {
    beta: { messages: { parse: async (params: Record<string, unknown>) => (calls.push(params), response) } },
  } as unknown as Anthropic;
  return { client, calls };
}

const event: RawEvent = {
  id: 1, session_id: "s", tool_name: "Edit", input: "{}", output: "ok",
  created_at: 0, status: "pending", attempts: 0, error: null,
};

describe("ClaudeCompressor", () => {
  it("sends model, effort, schema and fallbacks, and returns parsed observations", async () => {
    const parsed = { observations: [{ type: "change", title: "T", narrative: "N", facts: [], concepts: ["DB"], files: [] }], items: [], updates: [] };
    const { client, calls } = fakeClient({ stop_reason: "end_turn", parsed_output: parsed });
    const c = new ClaudeCompressor({ model: "claude-opus-5-5", effort: "low" }, client);
    const out = await c.observe([], [event]);
    expect(out.observations[0]?.concepts).toEqual(["db"]);
    const p = calls[0]!;
    expect(p.model).toBe("claude-opus-5-5");
    expect(p.fallbacks).toBe("default");
    expect((p.output_config as { effort: string }).effort).toBe("low");
  });

  it("throws RefusalError on refusal", async () => {
    const { client } = fakeClient({ stop_reason: "refusal", stop_details: { category: "cyber" }, parsed_output: null });
    await expect(new ClaudeCompressor({ model: "m", effort: "low" }, client).observe([], [event])).rejects.toBeInstanceOf(RefusalError);
  });

  it("makes no call when there is nothing to compress", async () => {
    const { client, calls } = fakeClient({});
    const c = new ClaudeCompressor({ model: "m", effort: "low" }, client);
    expect(await c.observe([], [])).toEqual({ observations: [], items: [], updates: [] });
    expect(await c.summarize([], [])).toBeNull();
    expect(calls).toHaveLength(0);
  });
});
