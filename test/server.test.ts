import type { AddressInfo } from "node:net";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { Processor } from "../src/worker/processor.js";
import { createWorker } from "../src/worker/server.js";
import { FakeCompressor, settings, tempStore } from "./helpers.js";

const store = tempStore();
const processor = new Processor(store, new FakeCompressor(), settings());
const server = createWorker(store, processor, settings());
let base = "";

beforeAll(async () => {
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
});
afterAll(() => new Promise<void>((r) => server.close(() => r())));

const post = (path: string, body: unknown) =>
  fetch(base + path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });

describe("worker HTTP", () => {
  it("answers health", async () => {
    expect(await (await fetch(`${base}/health`)).json()).toMatchObject({ ok: true });
  });

  it("takes hook events and serves them back", async () => {
    await post("/events/prompt", { session_id: "h1", cwd: "/tmp/web", prompt: "hello" });
    await post("/events/tool", { session_id: "h1", cwd: "/tmp/web", tool_name: "Edit", tool_input: {}, tool_response: "" });
    await post("/events/session-end", { session_id: "h1", cwd: "/tmp/web" });
    await processor.kick();
    const obs = (await (await fetch(`${base}/api/observations?project=web`)).json()) as unknown[];
    expect(obs).toHaveLength(1);
    const detail = (await (await fetch(`${base}/api/sessions/h1`)).json()) as { prompts: unknown[] };
    expect(detail.prompts).toHaveLength(1);
    const ctx = (await (await post("/events/session-start", { session_id: "h2", cwd: "/tmp/web" })).json()) as { context: string };
    expect(ctx.context).toContain("Used Edit");
  });

  it("returns 400 on bad input and 404 on unknown routes", async () => {
    expect((await post("/events/tool", { nope: true })).status).toBe(400);
    expect((await fetch(`${base}/api/observations?type=weird`)).status).toBe(400);
    expect((await fetch(`${base}/nope`)).status).toBe(404);
    expect((await fetch(`${base}/api/sessions/missing`)).status).toBe(404);
  });

  it("serves the viewer", async () => {
    const res = await fetch(`${base}/`);
    expect(res.headers.get("content-type")).toContain("text/html");
    expect(await res.text()).toContain("agent-memory");
  });
});
