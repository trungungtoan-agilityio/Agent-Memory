import { z } from "zod";
import { buildContext } from "../context/builder.js";
import { isSkippedTool, type Settings } from "../config.js";
import type { Store } from "../db/store.js";
import { cleanValue, isFullyPrivate, stripPrivate } from "../privacy.js";
import { projectFor } from "../project.js";
import { isAbsolute, relative, resolve, sep } from "node:path";
import { checkEdit } from "../code/guard.js";
import { currentBranch, repoId } from "../code/git.js";
import { readAssistantText } from "../history/transcript.js";
import type { CodeService } from "../code/service.js";
import type { Processor } from "./processor.js";

/** Opens the code map of the working tree holding a folder, or null when there is none yet. */
export type CodeProvider = (cwd: string) => CodeService | null;

/**
 * Claude Code hook payloads (the JSON a hook gets on stdin). Only the fields
 * we use are listed; unknown fields are ignored.
 */
const Base = z.object({
  session_id: z.string().min(1),
  cwd: z.string().default("."),
  /** Added by our hook client: the Claude Code process, to tie MCP calls to this session. */
  _claude_pid: z.number().int().optional(),
});
export const SessionStartPayload = Base.extend({ source: z.string().optional() });
export const PromptPayload = Base.extend({ prompt: z.string() });
export const ToolPayload = Base.extend({
  tool_name: z.string(),
  tool_input: z.unknown().optional(),
  tool_response: z.unknown().optional(),
});
export const SessionEndPayload = Base.extend({ transcript_path: z.string().optional() });
export const StopPayload = SessionEndPayload;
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
  stop(body: unknown): { read: number };
}

/** What the worker does with each hook event. Pure enough to test without HTTP. */
export interface IngestExtras {
  /** Called at session start: e.g. read new commits of the repository in the background. */
  onSessionStart?: (cwd: string) => void;
}

export function createIngest(store: Store, processor: Processor, settings: Settings, codeFor?: CodeProvider, extras: IngestExtras = {}): Ingest {
  const warnedBySession = new Map<string, Set<string>>();
  const placed = new Map<string, number>(); // session → when its place was last recorded
  const session = (id: string, cwd: string, claudePid?: number) => {
    const s = store.upsertSession(id, projectFor(cwd), cwd);
    if (Date.now() - (placed.get(id) ?? 0) > 60_000) {
      placed.set(id, Date.now());
      const code = codeFor?.(cwd);
      store.setSessionPlace(id, {
        claudePid: claudePid ?? null,
        root: code?.root ?? null,
        branch: code ? currentBranch(code.root) : null,
        repoId: code ? repoId(code.root) : null,
      });
    }
    return s;
  };
  /** Repository-relative path of a file in the session's working tree, or null if outside it. */
  const relPath = (code: CodeService, cwd: string, file: unknown): string | null => {
    if (typeof file !== "string" || !file) return null;
    const rel = relative(code.root, isAbsolute(file) ? file : resolve(cwd, file)).split(sep).join("/");
    return rel.startsWith("..") ? null : rel;
  };
  const EDITS = /^(Edit|MultiEdit|Write|NotebookEdit)$/;
  /** Queue what Claude wrote since the last read of its transcript (its reasons and decisions). */
  const readTranscript = (sessionId: string, path: string | undefined): number => {
    if (!path) return 0;
    const from = store.getSession(sessionId)?.transcript_offset ?? 0;
    const { texts, offset } = readAssistantText(path, from);
    for (const t of texts) store.addRawEvent(sessionId, "assistant", "", cleanValue(t, settings.maxToolChars));
    if (offset !== from) store.setTranscriptOffset(sessionId, offset);
    return texts.length;
  };

  return {
    sessionStart(body) {
      const p = SessionStartPayload.parse(body);
      const s = session(p.session_id, p.cwd, p._claude_pid);
      extras.onSessionStart?.(p.cwd);
      const memory = buildContext(store, s.project, settings.context);
      return { context: [memory, codeMapContext(codeFor?.(p.cwd) ?? null, settings)].filter(Boolean).join("\n\n") };
    },

    prompt(body) {
      const p = PromptPayload.parse(body);
      session(p.session_id, p.cwd, p._claude_pid);
      if (isFullyPrivate(p.prompt)) return { stored: false };
      store.addPrompt(p.session_id, stripPrivate(p.prompt));
      return { stored: true };
    },

    tool(body) {
      const p = ToolPayload.parse(body);
      if (EDITS.test(p.tool_name)) {
        session(p.session_id, p.cwd, p._claude_pid);
        const code = codeFor?.(p.cwd);
        const input = (p.tool_input ?? {}) as Record<string, unknown>;
        const rel = code ? relPath(code, p.cwd, input.file_path ?? input.notebook_path) : null;
        if (code && rel) store.touch(p.session_id, code.repo, rel, "edit");
      }
      if (isSkippedTool(p.tool_name, settings.skipTools)) return { queued: false };
      session(p.session_id, p.cwd, p._claude_pid);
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
      session(p.session_id, p.cwd, p._claude_pid);
      const code = codeFor?.(p.cwd);
      if (!code) return { output: null };
      let warned = warnedBySession.get(p.session_id);
      if (!warned) warnedBySession.set(p.session_id, (warned = new Set()));
      // another session (window, worktree, branch) on the same file?
      const rel = relPath(code, p.cwd, p.tool_input.file_path);
      const others = rel ? store.othersOn(code.repo, rel, p.session_id, 2 * 3_600_000) : [];
      const extra = {
        notes: others.map(
          (o) =>
            `- Another session (${o.session_id.slice(0, 8)}, branch ${o.branch ?? "?"}${o.root && o.root !== code.root ? `, worktree ${o.root}` : ""}) ${o.kind === "claim" ? `claimed ${o.path}` : "edited this file"} ${Math.max(1, Math.round((Date.now() - o.at) / 60_000))} min ago${o.note ? `: ${o.note}` : ""}. Coordinate (who_is_working) to avoid conflicting changes.`,
        ),
        keys: others.map((o) => `other:${o.session_id}`),
      };
      const d = checkEdit(code, p.tool_name, p.tool_input, p.cwd, settings.guard, warned, extra);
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

    stop(body) {
      // End of a turn: collect Claude's words, then compress what is queued.
      const p = StopPayload.parse(body);
      session(p.session_id, p.cwd, p._claude_pid);
      const read = readTranscript(p.session_id, p.transcript_path);
      if (store.countPending(p.session_id) > 0) void processor.kick();
      return { read };
    },

    sessionEnd(body) {
      const p = SessionEndPayload.parse(body);
      session(p.session_id, p.cwd);
      readTranscript(p.session_id, p.transcript_path);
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
  return `# Code map of this repository (agent-memory)
Before searching files or writing new code, use the agent-memory tools: find_feature (accepts Vietnamese or product words), where_is, symbol_info.
${map}`;
}
