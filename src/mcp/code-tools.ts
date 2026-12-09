import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { z } from "zod";
import type { SymbolKind } from "../code/extract.js";
import { formatFeatures, formatHits, formatInfo, type CodeService } from "../code/service.js";

const KINDS = ["function", "class", "method", "interface", "type", "enum", "variable", "component", "route", "test", "file"] as const;

const text = (t: string) => ({ content: [{ type: "text" as const, text: t }] });

/**
 * Code-map tools. `getCode` opens the index of the session's working tree on
 * first use; each call refreshes it if it is older than 30 s (only changed
 * files are parsed again).
 */
export function registerCodeTools(server: McpServer, getCode: () => CodeService): void {
  server.registerTool(
    "where_is",
    {
      description:
        "Find where something is defined in this repository: functions, classes, components, routes, files. " +
        "Use this BEFORE grepping or reading files, and before writing new code, to find existing code. " +
        "Words are matched against identifier words (camelCase is split) and file paths.",
      inputSchema: {
        query: z.string().min(1).describe("What you are looking for, e.g. 'receipt payment' or 'createUser'"),
        kinds: z.array(z.enum(KINDS)).optional().describe("Only these kinds of symbols"),
        include_tests: z.boolean().optional(),
        limit: z.number().int().min(1).max(50).optional(),
      },
    },
    async ({ query, kinds, include_tests, limit }) => {
      const code = getCode();
      await code.ensureFresh();
      const hits = code.whereIs(query, { kinds: kinds as SymbolKind[] | undefined, includeTests: include_tests, limit: limit ?? 15 });
      return text(formatHits(hits));
    },
  );

  server.registerTool(
    "symbol_info",
    {
      description:
        "Details of a symbol by name (or Class.method): signature, doc, members, what it calls, and who uses it (direct callers, importers, renderers).",
      inputSchema: { name: z.string().min(1) },
    },
    async ({ name }) => {
      const code = getCode();
      await code.ensureFresh();
      return text(formatInfo(code.info(name)));
    },
  );

  server.registerTool(
    "find_feature",
    {
      description:
        "Find the feature a request is about, using the words people use (Vietnamese or product terms such as \"phiếu thu\", \"đăng ký học\") or code words. " +
        "Returns its files, entry points (routes, components, classes), tests and events. Use it first when a task names a feature.",
      inputSchema: { query: z.string().min(1), limit: z.number().int().min(1).max(10).optional() },
    },
    async ({ query, limit }) => {
      const code = getCode();
      await code.ensureFresh();
      return text(formatFeatures(code.findFeature(query, limit ?? 3)));
    },
  );

  server.registerTool(
    "feature_map",
    {
      description: "List the features of this repository with their other names and size.",
      inputSchema: {},
    },
    async () => {
      const code = getCode();
      await code.ensureFresh();
      return text(code.featureMap(4000) || "No features yet.");
    },
  );

  server.registerTool(
    "glossary",
    {
      description:
        "Look up or add glossary entries mapping words people use (Vietnamese, product terms) to words in the code. " +
        "Add an entry when you learn that a term means some code, e.g. term \"phiếu thu\" → code [\"receipt\"].",
      inputSchema: {
        term: z.string().optional().describe("Look up entries matching this text; omit to list all"),
        add: z.array(z.object({ term: z.string().min(1), code: z.array(z.string().min(1)).min(1) })).optional(),
      },
    },
    async ({ term, add }) => {
      const code = getCode();
      const added = add?.length ? code.glossary.add(add) : 0;
      const list = term ? code.glossary.matches(term) : code.glossary.all();
      const body = list.length ? list.map((e) => `${e.term}: ${e.code.join(", ")}`).join("\n") : "No entries.";
      return text(add?.length ? `Added or extended ${added}.\n${body}` : body);
    },
  );
}
