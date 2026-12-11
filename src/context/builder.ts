import type { Settings } from "../config.js";
import type { Store } from "../db/store.js";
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

function renderSummary(s: Summary): string {
  const lines = [`### ${day(s.created_at)} — ${s.request}`];
  if (s.completed) lines.push(`- Done: ${s.completed}`);
  if (s.learned) lines.push(`- Learned: ${s.learned}`);
  if (s.next_steps) lines.push(`- Next: ${s.next_steps}`);
  return lines.join("\n");
}

function renderObservation(o: Observation): string {
  return `- #${o.id} ${ICON[o.type] ?? "•"} ${o.title}`;
}

/**
 * The text given to a new session: recent session summaries, then an index of
 * recent observations (titles and ids only, so Claude can fetch details with
 * the MCP tools when it needs them). Stops adding lines at the token budget.
 */
export function buildContext(
  store: Store,
  project: string,
  opts: Settings["context"],
): string {
  const summaries = store.recentSummaries(project, opts.summaries);
  const observations = store.recentObservations(project, opts.observations);
  if (summaries.length === 0 && observations.length === 0) return "";

  const header = `# Memory for project "${project}" (agent-memory)\nFrom earlier sessions. Use the agent-memory tools (search, timeline, get_observations) to read more.`;
  const parts: string[] = [header];
  let used = estimateTokens(header);
  const add = (text: string): boolean => {
    const cost = estimateTokens(text) + 1;
    if (used + cost > opts.tokenBudget) return false;
    parts.push(text);
    used += cost;
    return true;
  };

  if (summaries.length) {
    add("## Recent sessions");
    for (const s of summaries) if (!add(renderSummary(s))) break;
  }
  if (observations.length) {
    add("## Recent observations (newest first)");
    for (const o of observations) if (!add(renderObservation(o))) break;
  }
  return parts.join("\n\n");
}
