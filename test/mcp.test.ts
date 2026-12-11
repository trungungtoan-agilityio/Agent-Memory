import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { describe, expect, it } from "vitest";
import { createMcpServer } from "../src/mcp/server.js";
import { draft, tempStore } from "./helpers.js";

async function connect() {
  const store = tempStore();
  store.upsertSession("s1", "proj", "/proj");
  const ids = store.addObservations("s1", "proj", [
    draft({ title: "Chose SQLite over Postgres", type: "decision", concepts: ["db"] }),
    draft({ title: "Fixed flaky test", type: "bugfix" }),
  ]);
  process.env.AGENT_MEMORY_PROJECT = "proj";
  const server = createMcpServer(store, "/proj");
  delete process.env.AGENT_MEMORY_PROJECT;
  const [a, b] = InMemoryTransport.createLinkedPair();
  const client = new Client({ name: "test", version: "0" });
  await Promise.all([server.connect(a), client.connect(b)]);
  return { client, ids };
}

const textOf = (r: unknown) => (r as { content: { text: string }[] }).content.map((c) => c.text).join("\n");

describe("MCP server", () => {
  it("lists its tools", async () => {
    const { client } = await connect();
    const names = (await client.listTools()).tools.map((t) => t.name).sort();
    expect(names).toEqual([
      "claim", "feature_map", "find_feature", "forget", "get_observations", "glossary", "history", "impact", "pin", "recent_sessions", "search", "similar_code",
      "symbol_info", "timeline", "where_is", "who_is_working",
    ]);
  });

  it("searches, then fetches details", async () => {
    const { client, ids } = await connect();
    const found = textOf(await client.callTool({ name: "search", arguments: { query: "sqlite" } }));
    expect(found).toContain(`#${ids[0]}`);
    expect(found).not.toContain("flaky");
    const detail = textOf(await client.callTool({ name: "get_observations", arguments: { ids: [ids[0]] } }));
    expect(detail).toContain("Chose SQLite over Postgres");
    const tl = textOf(await client.callTool({ name: "timeline", arguments: { id: ids[1] } }));
    expect(tl).toContain("→ ");
  });
});
