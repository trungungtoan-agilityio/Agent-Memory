import type { SymbolKind } from "./extract.js";
import { similarTo } from "./guard.js";
import { formatImpact, impactOf, resolveTargets } from "./impact.js";
import { formatFeatures, formatHits, formatInfo, type CodeService } from "./service.js";

/**
 * The code-map tools as plain functions: name + arguments in, text out. The
 * worker runs them for every session (one shared index); the MCP server only
 * forwards calls, or runs them itself when no worker is reachable.
 */
export const CODE_TOOL_NAMES = ["where_is", "symbol_info", "find_feature", "feature_map", "glossary", "impact", "similar_code"] as const;
export type CodeToolName = (typeof CODE_TOOL_NAMES)[number];

type Args = Record<string, unknown>;
const str = (v: unknown) => (typeof v === "string" ? v : "");
const num = (v: unknown, d: number) => (typeof v === "number" && Number.isFinite(v) ? v : d);

export interface ToolExtras {
  /** History (features, decisions, bugs) of these code-map features, as text. */
  history?: (code: CodeService, featureKeys: string[]) => string;
}

export async function runCodeTool(code: CodeService, name: string, args: Args, extras: ToolExtras = {}): Promise<string> {
  if (name !== "glossary") await code.ensureFresh();
  switch (name as CodeToolName) {
    case "where_is":
      return formatHits(
        code.whereIs(str(args.query), {
          kinds: Array.isArray(args.kinds) ? (args.kinds as SymbolKind[]) : undefined,
          includeTests: args.include_tests === true,
          limit: num(args.limit, 15),
        }),
      );
    case "symbol_info":
      return formatInfo(code.info(str(args.name)));
    case "find_feature": {
      const found = code.findFeature(str(args.query), num(args.limit, 3));
      const text = formatFeatures(found);
      const past = found.length && extras.history ? extras.history(code, found.map((f) => f.feature.key)) : "";
      return past ? `${text}\n\n# History of these features\n${past}` : text;
    }
    case "feature_map":
      return code.featureMap(4000) || "No features yet.";
    case "glossary": {
      const add = Array.isArray(args.add) ? (args.add as { term: string; code: string[] }[]) : [];
      const added = add.length ? code.glossary.add(add) : 0;
      const term = str(args.term);
      const list = term ? code.glossary.matches(term) : code.glossary.all();
      const body = list.length ? list.map((e) => `${e.term}: ${e.code.join(", ")}`).join("\n") : "No entries.";
      return add.length ? `Added or extended ${added}.\n${body}` : body;
    }
    case "impact":
      return formatImpact(impactOf(code.index, resolveTargets(code.index, str(args.target)), num(args.depth, 2)));
    case "similar_code": {
      const hits = similarTo(code, str(args.name), undefined, 10);
      return hits.length ? formatHits(hits) : "Nothing similar found.";
    }
    default:
      throw new Error(`unknown code tool: ${name}`);
  }
}
