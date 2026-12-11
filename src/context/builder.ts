import type { Settings } from "../config.js";
import type { Store } from "../db/store.js";
import { History, type Item } from "../history/history.js";
import { projectLabel } from "../project.js";
import type { Observation, Summary } from "../types.js";

const ICON: Record<string, string> = {
  decision: "⚖️",
  bugfix: "🐛",
  feature: "✨",
  refactor: "♻️",
  discovery: "🔎",
  change: "📝",
};

/** Rough token estimate; good enough to keep injected context in budget. */
export function estimateTokens(text: string): number {
  return Math.ceil(text.length / 4);
}

function day(ms: number): string {
  return new Date(ms).toISOString().slice(0, 16).replace("T", " ");
}

function cut(text: string, max: number): string {
  const one = text.replace(/\s+/g, " ").trim();
  return one.length > max ? `${one.slice(0, max - 1)}…` : one;
}

/** One line per session: what was asked, and what is left. */
function renderSummary(s: Summary): string {
  const next = s.next_steps ? ` → next: ${cut(s.next_steps, 90)}` : "";
  return `- ${day(s.created_at).slice(0, 10)} ${cut(s.request, 110)}${next}`;
}

function renderItem(i: Item): string {
  return `- item #${i.id} [${i.kind}, ${i.status}] ${cut(i.title, 100)}${i.feature ? ` (${i.feature})` : ""}`;
}

function renderObservation(o: Observation): string {
  return `- #${o.id} ${ICON[o.type] ?? "•"} ${o.title}`;
}

/**
 * The text given to a new session: an index only, one line per thing, so
 * it stays small however much is stored. Pinned things first, then open work
 * (features in progress, open bugs), recent sessions and observations. Details
 * come through the MCP tools (get_observations, history). Stops at the budget.
 */
export function buildContext(store: Store, project: string, opts: Settings["context"]): string {
  const history = new History(store.db);
  const pinnedObs = store.pinnedObservations(project);
  const pinnedItems = history.pinned(project);
  const open = history
    .open(project, 20)
    .filter((i) => i.kind !== "decision" && !i.pinned);
  const summaries = store.recentSummaries(project, opts.summaries);
  const pinnedIds = new Set(pinnedObs.map((o) => o.id));
  const observations = store.recentObservations(project, opts.observations).filter((o) => !pinnedIds.has(o.id));
  if (!pinnedObs.length && !pinnedItems.length && !open.length && !summaries.length && !observations.length) return "";

  const header = `# Memory for "${projectLabel(project)}" (agent-memory)\nAn index of earlier work. Read details with get_observations (#id) and history; pin what must always be here, forget what is wrong.`;
  const parts: string[] = [header];
  let used = estimateTokens(header);
  const add = (text: string): boolean => {
    const cost = estimateTokens(text) + 1;
    if (used + cost > opts.tokenBudget) return false;
    parts.push(text);
    used += cost;
    return true;
  };
  const section = (title: string, lines: string[]) => {
    if (!lines.length || !add(title)) return;
    for (const l of lines) if (!add(l)) break;
  };

  section("## Pinned", [...pinnedItems.map(renderItem), ...pinnedObs.map(renderObservation)]);
  section("## Open work", open.map(renderItem));
  section("## Recent sessions", summaries.map(renderSummary));
  section("## Recent observations (newest first)", observations.map(renderObservation));
  return parts.join("\n");
}
