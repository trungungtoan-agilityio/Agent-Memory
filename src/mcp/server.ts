import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { z } from "zod";
import { claudePid } from "../claude-pid.js";
import { gitTopLevel, repoId, repoKey, repoRoot } from "../code/git.js";
import { formatItems, History, ITEM_KINDS } from "../history/history.js";
import { TeamFiles } from "../history/team.js";
import type { CodeService } from "../code/service.js";
import type { Store, WorkTouch } from "../db/store.js";
import { registerCodeTools, type CodeToolCaller } from "./code-tools.js";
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
  /** Runs code tools; default: an index opened in this process for defaultCwd. */
  callCode?: CodeToolCaller;
  /** Leave out the code tools (tests of the memory tools). */
  noCode?: boolean;
  /** The Claude Code process this server belongs to (ties MCP calls to a session). */
  claudePid?: number;
}

function ago(ms: number): string {
  const m = Math.round(ms / 60_000);
  return m < 1 ? "just now" : m < 60 ? `${m} min ago` : `${Math.round(m / 60)} h ago`;
}

function formatWork(rows: WorkTouch[], self: string | undefined, now = Date.now()): string {
  if (!rows.length) return "No other session is working on this repository right now.";
  const bySession = new Map<string, WorkTouch[]>();
  for (const r of rows) bySession.set(r.session_id, [...(bySession.get(r.session_id) ?? []), r]);
  return [...bySession.entries()]
    .map(([id, list]) => {
      const head = `## Session ${id.slice(0, 8)}${id === self ? " (this session)" : ""} — branch ${list[0]!.branch ?? "?"} at ${list[0]!.root ?? "?"}`;
      const lines = list.slice(0, 20).map((t) => `- ${t.kind === "claim" ? "claimed" : "edited"} ${t.path} ${ago(now - t.at)}${t.note ? ` — ${t.note}` : ""}`);
      return [head, ...lines].join("\n");
    })
    .join("\n\n");
}

export function createMcpServer(store: Store, defaultCwd = process.cwd(), opts: McpOptions = {}): McpServer {
  const server = new McpServer({ name: "agent-memory", version: "0.1.0" });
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
      store.markUsed("observation", items.map((o) => o.id));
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
    // the code index is loaded only when a code tool is first used here
    const local: CodeToolCaller = async (name, args) => {
      const [{ CodeService }, { runCodeTool }] = await Promise.all([import("../code/service.js"), import("../code/tools.js")]);
      return runCodeTool((code ??= new CodeService(defaultCwd)), name, args);
    };
    registerCodeTools(server, opts.callCode ?? local);
  }

  // ---- history: features, decisions, bugs --------------------------------------
  const history = new History(store.db);
  server.registerTool(
    "history",
    {
      description:
        "The history of this repository: features (in progress → in review → merged), decisions (what was chosen, why, what was rejected) and bugs (symptom, cause, fix, test), each with its steps, branches and commits. " +
        "Check it before redesigning something or fixing a bug that may have been fixed before.",
      inputSchema: {
        kind: z.enum(ITEM_KINDS).optional(),
        status: z.string().optional().describe("e.g. merged, in_progress, open, fixed, accepted"),
        feature: z.string().optional().describe("Code-map feature key (see feature_map / find_feature)"),
        query: z.string().optional().describe("Words to look for"),
        steps: z.boolean().optional().describe("Include each item's steps"),
        limit: z.number().int().min(1).max(100).optional(),
      },
    },
    ({ kind, status, feature, query, steps, limit }) => {
      const root = gitTopLevel(defaultCwd);
      if (!root) return text("Not inside a git working tree.");
      const items = history.list({ repoId: repoId(root), kind, status, feature, query, limit: limit ?? 20 });
      if (steps) store.markUsed("item", items.map((i) => i.id));
      return text(formatItems(items, history, steps ?? false));
    },
  );

  // ---- lifecycle: pin, forget, restore -----------------------------------------
  const KIND = z.enum(["observation", "item"]).describe("observation (#id from the memory index) or item (feature, decision, bug)");
  /** A changed item is written to the team's .agentmem/ when the repository has one. */
  const share = (kind: string, id: number) => {
    const root = gitTopLevel(defaultCwd);
    if (kind !== "item" || !root) return;
    const team = new TeamFiles(root);
    if (team.enabled()) team.exportFrom(history, repoId(root), [id]);
  };

  server.registerTool(
    "pin",
    {
      description: "Pin an observation or item so every new session of this project sees it (or unpin it). For facts that must not be missed, e.g. a decision everyone must follow.",
      inputSchema: { kind: KIND, id: z.number().int(), unpin: z.boolean().optional() },
    },
    ({ kind, id, unpin }) => text(store.setPinned(kind, id, !unpin) ? `${unpin ? "Unpinned" : "Pinned"} ${kind} #${id}.` : `No ${kind} #${id}.`),
  );

  server.registerTool(
    "forget",
    {
      description:
        "Forget an observation or item that is wrong or no longer true (it can be restored for 30 days with restore: true). A forgotten item is also removed for the team.",
      inputSchema: { kind: KIND, id: z.number().int(), restore: z.boolean().optional() },
    },
    ({ kind, id, restore }) => {
      const ok = restore ? store.restore(kind, id) : store.forget(kind, id);
      if (ok) share(kind, id);
      return text(ok ? `${restore ? "Restored" : "Forgot"} ${kind} #${id}.` : `No ${restore ? "forgotten " : ""}${kind} #${id}.`);
    },
  );

  // ---- parallel work: who is working where, and claims ----------------------
  const place = () => {
    const root = repoRoot(defaultCwd);
    const pid = opts.claudePid ?? claudePid();
    return { root, repo: repoKey(root), session: store.sessionByClaudePid(pid)?.id };
  };

  server.registerTool(
    "who_is_working",
    {
      description:
        "Other Claude sessions (other windows, worktrees or branches) working on this repository now: the files they edited in the last 2 hours and what they claimed. Check before starting work on shared code.",
      inputSchema: {},
    },
    () => {
      const { repo, session } = place();
      return text(formatWork(store.activeWork(repo, 2 * 3_600_000), session));
    },
  );

  server.registerTool(
    "claim",
    {
      description:
        "Tell other sessions which files or folders you are working on (a folder path ending in \"/\" covers everything under it). " +
        "Other sessions are warned before they edit them. Claims end when your session ends, or with release: true.",
      inputSchema: {
        paths: z.array(z.string().min(1)).min(1).describe("Repository-relative files or folders, e.g. src/receipts/"),
        note: z.string().optional().describe("What you are doing, shown to others"),
        release: z.boolean().optional().describe("Release these claims instead"),
      },
    },
    ({ paths, note, release }) => {
      const { repo, session } = place();
      if (!session) return text("This session is not known yet (no hook event received); claims need the agent-memory hooks.");
      const clean = paths.map((p) => p.replace(/^\.\//, ""));
      if (release) {
        const n = clean.reduce((acc, p) => acc + store.release(session, repo, p), 0);
        return text(`Released ${n} claim(s).`);
      }
      for (const p of clean) store.touch(session, repo, p, "claim", note ?? null);
      return text(`Claimed ${clean.join(", ")}.`);
    },
  );

  return server;
}

export async function runMcp(store: Store, callCode?: CodeToolCaller): Promise<void> {
  const server = createMcpServer(store, process.cwd(), { callCode });
  await server.connect(new StdioServerTransport());
}
