import { describe, expect, it } from "vitest";
import { MIGRATIONS } from "../src/db/schema.js";
import { Store, toFtsQuery } from "../src/db/store.js";
import { draft, tempStore } from "./helpers.js";

describe("Store", () => {
  it("runs migrations once and is reopenable", () => {
    const s = tempStore();
    const path = (s.db as unknown as { location(): string }).location();
    s.close();
    const again = new Store(path);
    const v = again.db.prepare("PRAGMA user_version").get() as { user_version: number };
    expect(v.user_version).toBe(MIGRATIONS.length);
    again.close();
  });

  it("numbers prompts per session", () => {
    const s = tempStore();
    s.upsertSession("s1", "proj", "/p");
    expect(s.addPrompt("s1", "first").prompt_number).toBe(1);
    expect(s.addPrompt("s1", "second").prompt_number).toBe(2);
  });

  it("searches observations with FTS, scoped by project and type", () => {
    const s = tempStore();
    s.upsertSession("s1", "alpha", "/a");
    s.upsertSession("s2", "beta", "/b");
    s.addObservations("s1", "alpha", [
      draft({ title: "Fixed sqlite locking", type: "bugfix", concepts: ["sqlite"] }),
      draft({ title: "Added login page", type: "feature", concepts: ["ui"] }),
    ]);
    s.addObservations("s2", "beta", [draft({ title: "sqlite in beta too" })]);

    expect(s.searchObservations({ query: "sqlite" }).length).toBe(2);
    expect(s.searchObservations({ query: "sqlite", project: "alpha" }).map((o) => o.title)).toEqual([
      "Fixed sqlite locking",
    ]);
    expect(s.searchObservations({ project: "alpha", type: "feature" }).map((o) => o.title)).toEqual([
      "Added login page",
    ]);
    // prefix match
    expect(s.searchObservations({ query: "lock" }).length).toBe(1);
  });

  it("matches Vietnamese text with or without diacritics", () => {
    const s = tempStore();
    s.upsertSession("s1", "p", "/p");
    s.addObservations("s1", "p", [draft({ title: "Sửa lỗi đăng nhập", narrative: "Lỗi do token hết hạn." })]);
    expect(s.searchObservations({ query: "đăng nhập" }).length).toBe(1);
    expect(s.searchObservations({ query: "loi token" }).length).toBe(1);
  });

  it("never throws on FTS syntax in user input", () => {
    const s = tempStore();
    s.upsertSession("s1", "p", "/p");
    s.addObservations("s1", "p", [draft()]);
    for (const q of ['"', "AND OR NOT", "a*b(", "col:val", "^"]) {
      expect(() => s.searchObservations({ query: q })).not.toThrow();
    }
    expect(toFtsQuery("  ")).toBe("");
  });

  it("returns a timeline around an observation", () => {
    const s = tempStore();
    s.upsertSession("s1", "p", "/p");
    const ids = s.addObservations("s1", "p", [1, 2, 3, 4, 5].map((n) => draft({ title: `t${n}` })));
    expect(s.timeline(ids[2]!, 1, 1).map((o) => o.title)).toEqual(["t2", "t3", "t4"]);
    expect(s.timeline(9999, 1, 1)).toEqual([]);
  });

  it("parks events as failed after max attempts", () => {
    const s = tempStore();
    s.upsertSession("s1", "p", "/p");
    const id = s.addRawEvent("s1", "Bash", "ls", "a b");
    s.markEventsFailed([id], "boom", 2);
    expect(s.countPending()).toBe(1);
    s.markEventsFailed([id], "boom", 2);
    expect(s.countPending()).toBe(0);
    expect(s.stats().failed).toBe(1);
  });
});
