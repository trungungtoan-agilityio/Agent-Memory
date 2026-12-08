import { describe, expect, it } from "vitest";
import { buildContext, estimateTokens } from "../src/context/builder.js";
import { draft, tempStore } from "./helpers.js";

describe("buildContext", () => {
  it("is empty for an unknown project", () => {
    expect(buildContext(tempStore(), "none", { summaries: 5, observations: 30, tokenBudget: 4000 })).toBe("");
  });

  it("stays within the token budget", () => {
    const s = tempStore();
    s.upsertSession("s1", "p", "/p");
    s.addObservations("s1", "p", Array.from({ length: 200 }, (_, i) => draft({ title: `Observation number ${i} with a long title` })));
    const ctx = buildContext(s, "p", { summaries: 5, observations: 200, tokenBudget: 300 });
    expect(estimateTokens(ctx)).toBeLessThanOrEqual(300);
    expect(ctx).toContain("Observation number 199");
  });
});
