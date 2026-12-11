import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Compressor, ObserveResult } from "../src/compress/compressor.js";
import type { Item } from "../src/history/history.js";
import { SettingsSchema, type Settings } from "../src/config.js";
import { Store } from "../src/db/store.js";
import type { Observation, ObservationDraft, Prompt, RawEvent, SummaryDraft } from "../src/types.js";

export function tempStore(): Store {
  return new Store(join(mkdtempSync(join(tmpdir(), "agent-memory-")), "test.db"));
}

export function settings(over: Partial<Settings> = {}): Settings {
  return { ...SettingsSchema.parse({}), ...over };
}

export function draft(over: Partial<ObservationDraft> = {}): ObservationDraft {
  return {
    type: "discovery",
    title: "Token refresh uses a mutex",
    narrative: "Found that auth tokens are refreshed under a mutex.",
    facts: ["src/auth.ts holds the mutex"],
    concepts: ["auth"],
    files: ["src/auth.ts"],
    ...over,
  };
}

/** A compressor that records its calls and answers from a script. */
export class FakeCompressor implements Compressor {
  observed: RawEvent[][] = [];
  summarized: { prompts: Prompt[]; observations: Observation[] }[] = [];
  failWith: Error | null = null;
  openSeen: Item[][] = [];
  /** Extra history to return from the next observe calls. */
  extra: Pick<ObserveResult, "items" | "updates"> = { items: [], updates: [] };

  constructor(private readonly perEvent: (e: RawEvent) => ObservationDraft[] = (e) => [draft({ title: `Used ${e.tool_name}` })]) {}

  async observe(_prompts: Prompt[], events: RawEvent[], openItems: Item[] = []): Promise<ObserveResult> {
    if (this.failWith) throw this.failWith;
    this.observed.push(events);
    this.openSeen.push(openItems);
    return { observations: events.flatMap(this.perEvent), ...this.extra };
  }

  async summarize(prompts: Prompt[], observations: Observation[]): Promise<SummaryDraft | null> {
    this.summarized.push({ prompts, observations });
    return {
      request: prompts[0]?.text ?? "",
      investigated: "code",
      learned: `${observations.length} things`,
      completed: "the task",
      next_steps: "",
    };
  }
}
