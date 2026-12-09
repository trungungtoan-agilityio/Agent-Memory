import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { z } from "zod";
import type { CodeToolName } from "../code/tools.js";

const KINDS = ["function", "class", "method", "interface", "type", "enum", "variable", "component", "route", "test", "file"] as const;

/** Runs one code tool and returns its text (through the worker, or in this process). */
export type CodeToolCaller = (name: CodeToolName, args: Record<string, unknown>) => Promise<string>;

const text = (t: string) => ({ content: [{ type: "text" as const, text: t }] });

/** The MCP side of the code-map tools: descriptions and input schemas only. */
export function registerCodeTools(server: McpServer, call: CodeToolCaller): void {
  const tool = (name: CodeToolName, description: string, inputSchema: Record<string, z.ZodType>) =>
    server.registerTool(name, { description, inputSchema }, async (args: Record<string, unknown>) => text(await call(name, args)));

  tool(
    "where_is",
    "Find where something is defined in this repository: functions, classes, components, routes, files. " +
      "Use this BEFORE grepping or reading files, and before writing new code, to find existing code. " +
      "Words are matched against identifier words (camelCase is split) and file paths; Vietnamese and product words go through the glossary.",
    {
      query: z.string().min(1).describe("What you are looking for, e.g. 'receipt payment', 'createUser' or 'phiếu thu'"),
      kinds: z.array(z.enum(KINDS)).optional().describe("Only these kinds of symbols"),
      include_tests: z.boolean().optional(),
      limit: z.number().int().min(1).max(50).optional(),
    },
  );
  tool(
    "symbol_info",
    "Details of a symbol by name (or Class.method): signature, doc, members, what it calls, and who uses it (direct callers, importers, renderers).",
    { name: z.string().min(1) },
  );
  tool(
    "find_feature",
    "Find the feature a request is about, using the words people use (Vietnamese or product terms such as \"phiếu thu\", \"đăng ký học\") or code words. " +
      "Returns its files, entry points (routes, components, classes), tests and events. Use it first when a task names a feature.",
    { query: z.string().min(1), limit: z.number().int().min(1).max(10).optional() },
  );
  tool("feature_map", "List the features of this repository with their other names and size.", {});
  tool(
    "glossary",
    "Look up or add glossary entries mapping words people use (Vietnamese, product terms) to words in the code. " +
      "Add an entry when you learn that a term means some code, e.g. term \"phiếu thu\" → code [\"receipt\"].",
    {
      term: z.string().optional().describe("Look up entries matching this text; omit to list all"),
      add: z.array(z.object({ term: z.string().min(1), code: z.array(z.string().min(1)).min(1) })).optional(),
    },
  );
  tool(
    "impact",
    "Before changing a function, class, component or file: everything that can break. Direct and indirect callers, importers, " +
      "UI that renders it, routes it handles, listeners/emitters of the events it uses, and the tests to run.",
    {
      target: z.string().min(1).describe("Symbol name (createReceipt, ReceiptService.pay) or a repository-relative file path"),
      depth: z.number().int().min(1).max(4).optional().describe("How many levels of callers to follow (default 2)"),
    },
  );
  tool(
    "similar_code",
    "Before writing a new function, class or component: existing definitions with nearly the same name words. Reuse or extend them instead of duplicating.",
    { name: z.string().min(1).describe("The name you are about to create, e.g. createReceiptPdf") },
  );
}
