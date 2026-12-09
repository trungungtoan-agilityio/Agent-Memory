import { readFileSync } from "node:fs";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { fileURLToPath } from "node:url";
import { ZodError } from "zod";
import type { Settings } from "../config.js";
import type { Store } from "../db/store.js";
import { OBSERVATION_TYPES, type ObservationType } from "../types.js";
import { runCodeTool, type ToolExtras } from "../code/tools.js";
import { createIngest, type CodeProvider, type IngestExtras } from "./ingest.js";
import type { Processor } from "./processor.js";

const VIEWER = fileURLToPath(new URL("../../viewer/index.html", import.meta.url));
const MAX_BODY = 5 * 1024 * 1024;

class HttpError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

async function readJson(req: IncomingMessage): Promise<unknown> {
  const chunks: Buffer[] = [];
  let size = 0;
  for await (const chunk of req) {
    size += (chunk as Buffer).length;
    if (size > MAX_BODY) throw new HttpError(413, "body too large");
    chunks.push(chunk as Buffer);
  }
  if (size === 0) return {};
  try {
    return JSON.parse(Buffer.concat(chunks).toString("utf8"));
  } catch {
    throw new HttpError(400, "body is not JSON");
  }
}

function send(res: ServerResponse, status: number, body: unknown, type = "application/json"): void {
  const text = type === "application/json" ? JSON.stringify(body) : String(body);
  res.writeHead(status, { "content-type": `${type}; charset=utf-8`, "cache-control": "no-store" });
  res.end(text);
}

function intParam(v: string | null, fallback: number, max = 500): number {
  const n = v == null ? NaN : Number.parseInt(v, 10);
  return Number.isFinite(n) && n > 0 ? Math.min(n, max) : fallback;
}

/**
 * The local worker: receives hook events, queues them for compression, and
 * serves the JSON API and the viewer. Listens on 127.0.0.1 only.
 */
export function createWorker(
  store: Store,
  processor: Processor,
  settings: Settings,
  codeFor?: CodeProvider,
  extras: IngestExtras & ToolExtras = {},
): Server {
  const ingest = createIngest(store, processor, settings, codeFor, extras);

  const routes: Record<string, (url: URL, req: IncomingMessage) => Promise<unknown> | unknown> = {
    "GET /health": () => ({ ok: true, pid: process.pid }),
    "POST /events/session-start": async (_u, req) => ingest.sessionStart(await readJson(req)),
    "POST /events/prompt": async (_u, req) => ingest.prompt(await readJson(req)),
    "POST /events/tool": async (_u, req) => ingest.tool(await readJson(req)),
    "POST /events/session-end": async (_u, req) => ingest.sessionEnd(await readJson(req)),
    "POST /events/pre-tool": async (_u, req) => ingest.preTool(await readJson(req)),
    "POST /events/stop": async (_u, req) => ingest.stop(await readJson(req)),
    "POST /code/tool": async (_u, req) => {
      const body = (await readJson(req)) as { cwd?: string; name?: string; args?: Record<string, unknown> };
      if (!body.cwd || !body.name) throw new HttpError(400, "cwd and name are required");
      const code = codeFor?.(body.cwd);
      if (!code) throw new HttpError(404, "no working tree at cwd");
      return { text: await runCodeTool(code, body.name, body.args ?? {}, extras) };
    },
    "POST /api/process": () => {
      void processor.kick();
      return { started: true };
    },
    "GET /api/stats": () => store.stats(),
    "GET /api/projects": () => store.listProjects(),
    "GET /api/sessions": (u) =>
      store.listSessions(u.searchParams.get("project") ?? undefined, intParam(u.searchParams.get("limit"), 50)),
    "GET /api/observations": (u) => {
      const type = u.searchParams.get("type");
      if (type && !OBSERVATION_TYPES.includes(type as ObservationType)) throw new HttpError(400, "unknown type");
      return store.searchObservations({
        query: u.searchParams.get("q") ?? undefined,
        project: u.searchParams.get("project") ?? undefined,
        type: (type as ObservationType) ?? undefined,
        limit: intParam(u.searchParams.get("limit"), 50),
      });
    },
    "GET /api/summaries": (u) => {
      const q = u.searchParams.get("q");
      const project = u.searchParams.get("project") ?? undefined;
      const limit = intParam(u.searchParams.get("limit"), 20);
      return q ? store.searchSummaries(q, project, limit) : store.recentSummaries(project, limit);
    },
  };

  return createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://localhost");
    void (async () => {
      try {
        if (req.method === "GET" && (url.pathname === "/" || url.pathname === "/index.html")) {
          return send(res, 200, readFileSync(VIEWER, "utf8"), "text/html");
        }
        const sessionMatch = /^\/api\/sessions\/([^/]+)$/.exec(url.pathname);
        if (req.method === "GET" && sessionMatch) {
          const id = decodeURIComponent(sessionMatch[1]!);
          const session = store.getSession(id);
          if (!session) throw new HttpError(404, "no such session");
          return send(res, 200, {
            session,
            prompts: store.promptsFor(id),
            observations: store.observationsForSession(id),
            summaries: store.recentSummaries(session.project, 50).filter((s) => s.session_id === id),
          });
        }
        const route = routes[`${req.method} ${url.pathname}`];
        if (!route) throw new HttpError(404, "not found");
        send(res, 200, await route(url, req));
      } catch (err) {
        if (err instanceof HttpError) send(res, err.status, { error: err.message });
        else if (err instanceof ZodError) send(res, 400, { error: "bad payload", issues: err.issues });
        else send(res, 500, { error: (err as Error).message });
      }
    })();
  });
}
