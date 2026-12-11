import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { z } from "zod";

/** Settings read from `<home>/settings.json`. Every field has a default. */
export const SettingsSchema = z.object({
  /** Port of the local worker (HTTP on 127.0.0.1 only). */
  port: z.number().int().min(1).max(65535).default(37888),
  /** Claude model used to compress events and write summaries. */
  model: z.string().default("claude-opus-5-5"),
  /** Effort for compression calls: lower is cheaper and faster. */
  effort: z.enum(["low", "medium", "high", "xhigh", "max"]).default("low"),
  /** Most raw tool events sent to Claude in one compression call. */
  batchSize: z.number().int().min(1).max(50).default(10),
  /** Characters kept from each tool input or output before storage. */
  maxToolChars: z.number().int().min(200).default(6000),
  /** Tools whose calls are never recorded. A trailing `*` matches a prefix. */
  skipTools: z
    .array(z.string())
    .default(["TodoWrite", "ListMcpResourcesTool", "mcp__agent-memory__*", "mcp__plugin_agent-memory*"]),
  /** What a new session is given. */
  context: z
    .object({
      summaries: z.number().int().min(0).default(5),
      observations: z.number().int().min(0).default(30),
      /** Rough budget for injected context, in tokens (estimated as chars / 4). */
      tokenBudget: z.number().int().min(200).default(4000),
    })
    .default({ summaries: 5, observations: 30, tokenBudget: 4000 }),
  /** How many times a failed compression batch is retried. */
  maxAttempts: z.number().int().min(1).default(3),
  /** Checks before Claude edits code (PreToolUse on Edit/MultiEdit/Write). */
  guard: z
    .object({
      /** off: no checks; warn: tell Claude; block-once: refuse the first time so Claude looks first. */
      mode: z.enum(["off", "warn", "block-once"]).default("block-once"),
      /** Warn when a changed symbol is used from at least this many other files. */
      impactFiles: z.number().int().min(1).default(3),
    })
    .default({ mode: "block-once", impactFiles: 3 }),
  /** Code map: feature names and glossary. */
  codeMap: z
    .object({
      /** Language of feature aliases and glossary terms Claude proposes. */
      aliasLanguage: z.string().default("Vietnamese"),
      /** Budget for the feature map given to a new session, in tokens. */
      contextTokens: z.number().int().min(0).default(1200),
      /** Working trees with more source files than this are not indexed. */
      maxFiles: z.number().int().min(1).default(50_000),
    })
    .default({ aliasLanguage: "Vietnamese", contextTokens: 1200, maxFiles: 50_000 }),
});

export type Settings = z.infer<typeof SettingsSchema>;

/** Folder that holds the database, settings and the worker's pid/log files. */
export function homeDir(): string {
  return process.env.AGENT_MEMORY_HOME ?? join(homedir(), ".agent-memory");
}

export function ensureHome(dir = homeDir()): string {
  if (!existsSync(dir)) mkdirSync(dir, { recursive: true });
  return dir;
}

export function dbPath(dir = homeDir()): string {
  return join(dir, "agent-memory.db");
}

export function loadSettings(dir = homeDir()): Settings {
  const file = join(dir, "settings.json");
  let raw: unknown = {};
  if (existsSync(file)) {
    try {
      raw = JSON.parse(readFileSync(file, "utf8"));
    } catch (err) {
      throw new Error(`agent-memory: ${file} is not valid JSON: ${(err as Error).message}`, { cause: err });
    }
  }
  const settings = SettingsSchema.parse(raw);
  const envPort = process.env.AGENT_MEMORY_PORT;
  if (envPort) settings.port = Number(envPort);
  return settings;
}

export function workerUrl(settings: Settings): string {
  return `http://127.0.0.1:${settings.port}`;
}

/** True when `tool` matches a skip pattern (exact, or prefix with trailing `*`). */
export function isSkippedTool(tool: string, patterns: string[]): boolean {
  return patterns.some((p) => (p.endsWith("*") ? tool.startsWith(p.slice(0, -1)) : tool === p));
}
