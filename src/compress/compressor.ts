import Anthropic from "@anthropic-ai/sdk";
import { betaZodOutputFormat } from "@anthropic-ai/sdk/helpers/beta/zod";
import { z } from "zod";
import type { Settings } from "../config.js";
import { OBSERVATION_TYPES, type Observation, type ObservationDraft, type Prompt, type RawEvent, type SummaryDraft } from "../types.js";
import type { Item, ItemDraft } from "../history/history.js";
import { OBSERVE_SYSTEM, SUMMARY_SYSTEM, renderObserveInput, renderSummaryInput } from "./prompts.js";

/** A step on an existing feature, decision or bug. */
export interface ItemUpdate {
  id: number;
  status: string;
  note: string;
}

/** What one batch of events turns into. */
export interface ObserveResult {
  observations: ObservationDraft[];
  /** New features, decisions and bugs (feature = code-map key, filled in by the worker). */
  items: Omit<ItemDraft, "feature">[];
  updates: ItemUpdate[];
}

/** Turns raw events into observations and history, and a session into a summary. */
export interface Compressor {
  observe(prompts: Prompt[], events: RawEvent[], openItems?: Item[]): Promise<ObserveResult>;
  summarize(prompts: Prompt[], observations: Observation[]): Promise<SummaryDraft | null>;
}

export const ObservationSchema = z.object({
  type: z.enum(OBSERVATION_TYPES),
  title: z.string(),
  narrative: z.string(),
  facts: z.array(z.string()),
  concepts: z.array(z.string()),
  files: z.array(z.string()),
});

const DetailsSchema = z.object({
  context: z.string(),
  decision: z.string(),
  reasons: z.string(),
  alternatives: z.string(),
  symptom: z.string(),
  cause: z.string(),
  fix: z.string(),
  test: z.string(),
});

export const ObserveResultSchema = z.object({
  observations: z.array(ObservationSchema),
  items: z.array(
    z.object({
      kind: z.enum(["feature", "decision", "bug"]),
      title: z.string(),
      status: z.string(),
      summary: z.string(),
      details: DetailsSchema,
      files: z.array(z.string()),
    }),
  ),
  updates: z.array(z.object({ id: z.number().int(), status: z.string(), note: z.string() })),
});

export const SummarySchema = z.object({
  request: z.string(),
  investigated: z.string(),
  learned: z.string(),
  completed: z.string(),
  next_steps: z.string(),
});

/** The model declined the request; retrying the same input will not help. */
export class RefusalError extends Error {}

/**
 * Compressor backed by the Claude API, with structured outputs so answers
 * always match the schemas above. Credentials come from the SDK's usual
 * sources (ANTHROPIC_API_KEY, ANTHROPIC_AUTH_TOKEN, or an `ant auth login` profile).
 */
export class ClaudeCompressor implements Compressor {
  private readonly client: Anthropic;

  constructor(
    private readonly settings: Pick<Settings, "model" | "effort">,
    client?: Anthropic,
  ) {
    this.client = client ?? new Anthropic();
  }

  async observe(prompts: Prompt[], events: RawEvent[], openItems: Item[] = []): Promise<ObserveResult> {
    if (events.length === 0) return { observations: [], items: [], updates: [] };
    const result = await this.ask(OBSERVE_SYSTEM, renderObserveInput(prompts, events, openItems), ObserveResultSchema);
    const known = new Set(openItems.map((i) => i.id));
    const trim = (d: Record<string, string>) => Object.fromEntries(Object.entries(d).filter(([, v]) => v.trim()));
    return {
      observations: result.observations.map(clip),
      items: result.items.filter((i) => i.title.trim()).map((i) => ({ ...i, details: trim(i.details) })),
      updates: result.updates.filter((u) => known.has(u.id)),
    };
  }

  async summarize(prompts: Prompt[], observations: Observation[]): Promise<SummaryDraft | null> {
    if (prompts.length === 0 && observations.length === 0) return null;
    return this.ask(SUMMARY_SYSTEM, renderSummaryInput(prompts, observations), SummarySchema);
  }

  private async ask<T extends z.ZodType>(system: string, input: string, schema: T): Promise<z.infer<T>> {
    const response = await this.client.beta.messages.parse({
      model: this.settings.model,
      max_tokens: 16000,
      system,
      messages: [{ role: "user", content: input }],
      output_config: { effort: this.settings.effort, format: betaZodOutputFormat(schema) },
      // On a policy decline the API re-runs the request on a fallback model.
      betas: ["server-side-fallback-2026-07-01"],
      fallbacks: "default",
    });
    if (response.stop_reason === "refusal") {
      throw new RefusalError(`model declined: ${response.stop_details?.category ?? "unknown"}`);
    }
    if (response.stop_reason === "max_tokens") throw new Error("answer was cut off at max_tokens");
    if (response.parsed_output == null) throw new Error("answer did not match the schema");
    return response.parsed_output as z.infer<T>;
  }
}

function clip(o: ObservationDraft): ObservationDraft {
  return {
    ...o,
    title: o.title.slice(0, 120),
    facts: o.facts.slice(0, 8),
    concepts: o.concepts.map((c) => c.toLowerCase()).slice(0, 8),
    files: o.files.slice(0, 20),
  };
}
