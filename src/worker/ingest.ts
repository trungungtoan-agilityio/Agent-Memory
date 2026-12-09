import { z } from "zod";
import { buildContext } from "../context/builder.js";
import { isSkippedTool, type Settings } from "../config.js";
import type { Store } from "../db/store.js";
import { cleanValue, isFullyPrivate, stripPrivate } from "../privacy.js";
import { projectFor } from "../project.js";
import { checkEdit } from "../code/guard.js";
import type { CodeService } from "../code/service.js";
import type { Processor } from "./processor.js";

/** Opens the code map of the working tree holding a folder, or null when there is none yet. */
export type CodeProvider = (cwd: string) => CodeService | null;

/**
 * Claude Code hook payloads (the JSON a hook gets on stdin). Only the fields
 * we use are listed; unknown fields are ignored.
 */
const Base = z.object({ session_id: z.string().min(1), cwd: z.string().default(".") });
export const SessionStartPayload = Base.extend({ source: z.string().optional() });
export const PromptPayload = Base.extend({ prompt: z.string() });
export const ToolPayload = Base.extend({
  tool_name: z.string(),
  tool_input: z.unknown().optional(),
  tool_response: z.unknown().optional(),
});
export const SessionEndPayload = Base;
export const PreToolPayload = Base.extend({ tool_name: z.string(), tool_input: z.record(z.string(), z.unknown()).default({}) });

/** What a PreToolUse hook prints: Claude Code's hookSpecificOutput. */
export interface PreToolOutput {
  hookSpecificOutput: {
    hookEventName: "PreToolUse";
    permissionDecision: "allow" | "deny";
    permissionDecisionReason: string;
    additionalContext?: string;
  };
}

export interface Ingest {
  sessionStart(body: unknown): { context: string };
  prompt(body: unknown): { stored: boolean };
  tool(body: unknown): { queued: boolean };
  sessionEnd(body: unknown): { ok: true };
  preTool(body: unknown): { output: PreToolOutput | null };
}

/** What the worker does with each hook event. Pure enough to test without HTTP. */
export function createIngest(store: Store, processor: Processor, settings: Settings, codeFor?: CodeProvider): Ingest {
  const session = (id: string, cwd: string) => store.upsertSession(id, projectFor(cwd), cwd);
  const warnedBySession = new Map<string, Set<string>>();

  return {
    sessionStart(body) {
      const p = SessionStartPayload.parse(body);
      const s = session(p.session_id, p.cwd);
      const memory = buildContext(store, s.project, settings.context);
      return { context: [memory, codeMapContext(codeFor?.(p.cwd) ?? null, settings)].filter(Boolean).join("\n\n") };
    },

    prompt(body) {
      const p = PromptPayload.parse(body);
      session(p.session_id, p.cwd);
      if (isFullyPrivate(p.prompt)) return { stored: false };
      store.addPrompt(p.session_id, stripPrivate(p.prompt));
      return { stored: true };
    },

    tool(body) {
      const p = ToolPayload.parse(body);
      if (isSkippedTool(p.tool_name, settings.skipTools)) return { queued: false };
      session(p.session_id, p.cwd);
      store.addRawEvent(
        p.session_id,
        p.tool_name,
        cleanValue(p.tool_input, settings.maxToolChars),
        cleanValue(p.tool_response, settings.maxToolChars),
      );
      // Process in batches: start once a batch is full; session end flushes the rest.
      if (store.countPending(p.session_id) >= settings.batchSize) void processor.kick();
      return { queued: true };
    },

    preTool(body) {
      const p = PreToolPayload.parse(body);
      if (!/^(Edit|MultiEdit|Write)$/.test(p.tool_name)) return { output: null };
      const code = codeFor?.(p.cwd);
      if (!code || !code.isIndexed()) return { output: null };
      let warned = warnedBySession.get(p.session_id);
      if (!warned) warnedBySession.set(p.session_id, (warned = new Set()));
      const d = checkEdit(code, p.tool_name, p.tool_input, p.cwd, settings.guard, warned);
      if (!d) return { output: null };
      return {
        output: {
          hookSpecificOutput: {
            hookEventName: "PreToolUse",
            permissionDecision: d.decision,
            permissionDecisionReason: d.message,
            ...(d.decision === "allow" ? { additionalContext: d.message } : {}),
          },
        },
      };
    },

    sessionEnd(body) {
      const p = SessionEndPayload.parse(body);
      session(p.session_id, p.cwd);
      store.endSession(p.session_id);
      processor.requestSummary(p.session_id);
      void processor.kick();
      return { ok: true };
    },
  };
}

/** The feature map of the working tree, when it has been indexed. */
function codeMapContext(code: CodeService | null, settings: Settings): string {
  if (!code || settings.codeMap.contextTokens === 0 || !code.isIndexed()) return "";
  const map = code.featureMap(settings.codeMap.contextTokens);
  if (!map) return "";
  return `# Code map of this repository (recall-mem)
Before searching files or writing new code, use the recall-mem tools: find_feature (accepts Vietnamese or product words), where_is, symbol_info.
${map}`;
}
