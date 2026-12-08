import { describe, expect, it } from "vitest";
import { cleanValue, isFullyPrivate, REDACTED, stripPrivate, truncate } from "../src/privacy.js";

describe("privacy", () => {
  it("removes private blocks, across lines and case", () => {
    expect(stripPrivate("key <private>sk-123</private> ok")).toBe(`key ${REDACTED} ok`);
    expect(stripPrivate("a <PRIVATE>x\ny</Private> b")).toBe(`a ${REDACTED} b`);
  });

  it("hides everything after an unclosed tag", () => {
    expect(stripPrivate("visible <private> secret forever")).toBe(`visible ${REDACTED}`);
  });

  it("detects fully private prompts", () => {
    expect(isFullyPrivate("<private>all of it</private>")).toBe(true);
    expect(isFullyPrivate("hi <private>x</private>")).toBe(false);
  });

  it("truncates long values and serializes objects", () => {
    expect(truncate("x".repeat(500), 100).length).toBeLessThan(140);
    expect(cleanValue({ a: "<private>s</private>" }, 1000)).toBe(`{"a":"${REDACTED}"}`);
    expect(cleanValue(undefined, 10)).toBe("");
  });
});
