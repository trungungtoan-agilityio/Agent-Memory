import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { z } from "zod";
import { CodeService } from "../code/service.js";
import type { Store } from "../db/store.js";
import { registerCodeTools } from "./code-tools.js";
import { projectFor } from "../project.js";
import { OBSERVATION_TYPES, type Observation, type Summary } from "../types.js";

function line(o: Observation): string {
  const date = new Date(o.created_at).toISOString().slice(0, 10);
  return `#${o.id} [${o.type}] ${date} ${o.title}`;
}

function full(o: Observation): string {
  const parts = [`## #${o.id} [${o.type}] ${o.title}`, `project: ${o.project} · session: ${o.session_id} · ${new Date(o.created_at).toISOString()}`, o.narrative];
  if (o.facts.length) parts.push(`Facts:\n${o.facts.map((f) => `- ${f}`).join("\n")}`);
  if (o.files.length) parts.push(`Files: ${o.files.join(", ")}`);
  if (o.concepts.length) parts.push(`Concepts: ${o.concepts.join(", ")}`);
  return parts.join("\n");
}

function summaryText(s: Summary): string {
  return `## Session ${s.session_id} (${new Date(s.created_at).toISOString().slice(0, 10)})\nRequest: ${s.request}\nCompleted: ${s.completed}\nLearned: ${s.learned}\nNext: ${s.next_steps}`;
}

const text = (t: string) => ({ content: [{ type: "text" as const, text: t }] });

/**
 * MCP tools that let Claude look things up in its memory. Results come back
 * in layers: `search` gives a short index, `get_observations` the details.
 */
export interface McpOptions {
  /** Open the code index of the working tree (default: the one holding defaultCwd). */
  code?: () => CodeService;
  /** Leave out the code tools (tests of the memory tools). */
  noCode?: boolean;
}

export function createMcpServer(store: Store, defaultCwd = process.cwd(), opts: McpOptions = {}): McpServer {
  const server = new McpServer({ name: "recall-mem", version: "0.1.0" });
  const defaultProject = projectFor(defaultCwd);

  server.registerTool(
    "search",
    {
      description:
        "Search past observations and session summaries. Returns an index (ids and titles); fetch details with get_observations.",
      inputSchema: {
        query: z.string().describe("Words to look for").optional(),
        project: z.string().describe(`Project name; defaults to "${defaultProject}". Use "*" for all projects.`).optional(),
        type: z.enum(OBSERVATION_TYPES).optional(),
        limit: z.number().int().min(1).max(100).optional(),
      },
    },
    ({ query, project, type, limit }) => {
      const p = project === "*" ? undefined : (project ?? defaultProject);
      const obs = store.searchObservations({ query, project: p, type, limit: limit ?? 20 });
      const sums = query ? store.searchSummaries(query, p, 5) : [];
      const out: string[] = [];
      out.push(obs.length ? `Observations:\n${obs.map(line).join("\n")}` : "No observations found.");
      if (sums.length) out.push(`Sessions:\n${sums.map((s) => `- ${s.session_id}: ${s.request}`).join("\n")}`);
      return text(out.join("\n\n"));
    },
  );

  server.registerTool(
    "timeline",
    {
      description: "Show what happened around one observation (same project, in order).",
      inputSchema: {
        id: z.number().int().describe("Observation id"),
        before: z.number().int().min(0).max(50).optional(),
        after: z.number().int().min(0).max(50).optional(),
      },
    },
    ({ id, before, after }) => {
      const items = store.timeline(id, before ?? 5, after ?? 5);
      if (!items.length) return text(`No observation #${id}.`);
      return text(items.map((o) => `${o.id === id ? "→ " : "  "}${line(o)}`).join("\n"));
    },
  );

  server.registerTool(
    "get_observations",
    {
      description: "Full details of observations by id.",
      inputSchema: { ids: z.array(z.number().int()).min(1).max(50) },
    },
    ({ ids }) => {
      const items = store.getObservations(ids);
      return text(items.length ? items.map(full).join("\n\n") : "None of these ids exist.");
    },
  );

  server.registerTool(
    "recent_sessions",
    {
      description: "Summaries of the most recent sessions of a project.",
      inputSchema: {
        project: z.string().optional(),
        limit: z.number().int().min(1).max(20).optional(),
      },
    },
    ({ project, limit }) => {
      const p = project === "*" ? undefined : (project ?? defaultProject);
      const items = store.recentSummaries(p, limit ?? 5);
      return text(items.length ? items.map(summaryText).join("\n\n") : "No session summaries yet.");
    },
  );

  if (!opts.noCode) {
    let code: CodeService | null = null;
    registerCodeTools(server, opts.code ?? (() => (code ??= new CodeService(defaultCwd))));
  }

  return server;
}

export async function runMcp(store: Store): Promise<void> {
  const server = createMcpServer(store);
  await server.connect(new StdioServerTransport());
}
