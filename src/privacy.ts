/**
 * Privacy filters applied before anything is stored.
 *
 * - Text inside `<private>…</private>` is removed (the tag can span lines).
 * - Long values are cut to a maximum length.
 */

const PRIVATE_BLOCK = /<private>[\s\S]*?<\/private>/gi;
/** An opening tag left without its closing tag hides everything after it. */
const UNCLOSED_PRIVATE = /<private>[\s\S]*$/i;

export const REDACTED = "[private]";

export function stripPrivate(text: string): string {
  return text.replace(PRIVATE_BLOCK, REDACTED).replace(UNCLOSED_PRIVATE, REDACTED);
}

export function truncate(text: string, max: number): string {
  if (text.length <= max) return text;
  const keep = Math.max(0, max - 40);
  return `${text.slice(0, keep)}\n…[cut ${text.length - keep} chars]`;
}

/** Turn any tool input or output into a cleaned, bounded string. */
export function cleanValue(value: unknown, max: number): string {
  let text: string;
  if (typeof value === "string") text = value;
  else if (value === undefined) text = "";
  else {
    try {
      text = JSON.stringify(value);
    } catch {
      text = String(value);
    }
  }
  return truncate(stripPrivate(text), max);
}

/** True when the whole prompt is private, so it should not be stored at all. */
export function isFullyPrivate(text: string): boolean {
  return stripPrivate(text).replaceAll(REDACTED, "").trim() === "";
}
