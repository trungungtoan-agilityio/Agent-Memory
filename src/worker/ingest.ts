import { z } from "zod";
import { buildContext } from "../context/builder.js";
import { isSkippedTool, type Settings } from "../config.js";
import type { Store } from "../db/store.js";
import { cleanValue, isFullyPrivate, stripPrivate } from "../privacy.js";
import { projectFor } from "../project.js";
import type { Processor } from "./processor.js";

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

export interface Ingest {
  sessionStart(body: unknown): { context: string };
  prompt(body: unknown): { stored: boolean };
  tool(body: unknown): { queued: boolean };
  sessionEnd(body: unknown): { ok: true };
}

/** What the worker does with each hook event. Pure enough to test without HTTP. */
export function createIngest(store: Store, processor: Processor, settings: Settings): Ingest {
  const session = (id: string, cwd: string) => store.upsertSession(id, projectFor(cwd), cwd);

  return {
    sessionStart(body) {
      const p = SessionStartPayload.parse(body);
      const s = session(p.session_id, p.cwd);
      return { context: buildContext(store, s.project, settings.context) };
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
