/**
 * Word handling shared by the code index and search: identifiers are split
 * into words ("getReceiptByID" → get receipt by id) so a search for
 * "receipt" finds them, and Vietnamese text loses its accents for matching.
 */

/** Split an identifier or path into lowercase words. */
export function splitIdentifier(name: string): string[] {
  return name
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2") // fooBar → foo Bar
    .replace(/([A-Z]+)([A-Z][a-z])/g, "$1 $2") // HTTPServer → HTTP Server
    .split(/[^\p{L}\p{N}]+/u)
    .map((w) => w.toLowerCase())
    .filter((w) => w.length > 0);
}

/** Lowercase, remove Vietnamese (and other) accents; đ becomes d. */
export function foldAccents(text: string): string {
  return text
    .normalize("NFD")
    .replace(/\p{M}+/gu, "")
    .replace(/đ/g, "d")
    .replace(/Đ/g, "D")
    .toLowerCase();
}

/** Words of free text, accents removed, identifiers split. */
export function queryWords(text: string): string[] {
  return [...new Set(text.split(/\s+/).flatMap((t) => splitIdentifier(t).map(foldAccents)))];
}

/** Searchable text for an identifier: the name itself plus its words. */
export function searchTerms(...names: string[]): string {
  const words = new Set<string>();
  for (const n of names) {
    if (!n) continue;
    words.add(n.toLowerCase());
    for (const w of splitIdentifier(n)) words.add(w);
  }
  return [...words].join(" ");
}

const STOP = new Set(["src", "lib", "index", "ts", "tsx", "js", "jsx", "mjs", "cjs", "app", "components", "utils"]);

/** Words of a file path, without the usual noise folders. */
export function pathTerms(path: string): string {
  return splitIdentifier(path)
    .filter((w) => !STOP.has(w))
    .join(" ");
}
