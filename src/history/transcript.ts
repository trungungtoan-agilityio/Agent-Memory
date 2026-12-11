import { closeSync, openSync, readSync, statSync } from "node:fs";

/**
 * Claude's own words from a Claude Code transcript (JSONL): the reasoning
 * and decisions it wrote between tool calls, which tool events alone miss.
 * Reads only what was added since `offset` (bytes) and only whole lines.
 */
export function readAssistantText(path: string, offset: number, maxBytes = 2 * 1024 * 1024): { texts: string[]; offset: number } {
  let size: number;
  try {
    size = statSync(path).size;
  } catch {
    return { texts: [], offset };
  }
  if (size < offset) offset = 0; // transcript was replaced
  if (size === offset) return { texts: [], offset };
  const start = Math.max(offset, size - maxBytes); // after a long gap, keep the newest part
  const buf = Buffer.alloc(size - start);
  const fd = openSync(path, "r");
  try {
    readSync(fd, buf, 0, buf.length, start);
  } finally {
    closeSync(fd);
  }
  const text = buf.toString("utf8");
  const lastNewline = text.lastIndexOf("\n");
  if (lastNewline < 0) return { texts: [], offset };
  const texts: string[] = [];
  const lines = text.slice(0, lastNewline).split("\n");
  if (start > offset) lines.shift(); // first line may be cut
  for (const line of lines) {
    if (!line.trim()) continue;
    try {
      const entry = JSON.parse(line) as { type?: string; message?: { content?: unknown } };
      if (entry.type !== "assistant" || !Array.isArray(entry.message?.content)) continue;
      const said = (entry.message.content as { type?: string; text?: string }[])
        .filter((b) => b.type === "text" && typeof b.text === "string")
        .map((b) => b.text!.trim())
        .filter(Boolean)
        .join("\n");
      if (said.length >= 40) texts.push(said);
    } catch {
      /* not JSON: skip */
    }
  }
  return { texts, offset: start + Buffer.byteLength(text.slice(0, lastNewline + 1)) };
}
