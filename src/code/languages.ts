import { createRequire } from "node:module";
import { extname } from "node:path";
import { Language, Parser } from "web-tree-sitter";

/**
 * Languages the code index understands. Each maps file extensions to a
 * tree-sitter grammar shipped as WASM (no native build). Add a language by
 * adding an entry here and, if its syntax differs, cases in extract.ts.
 */
export type LangId = "typescript" | "tsx" | "javascript";

const require = createRequire(import.meta.url);

const GRAMMARS: Record<LangId, () => string> = {
  typescript: () => require.resolve("tree-sitter-typescript/tree-sitter-typescript.wasm"),
  tsx: () => require.resolve("tree-sitter-typescript/tree-sitter-tsx.wasm"),
  javascript: () => require.resolve("tree-sitter-javascript/tree-sitter-javascript.wasm"),
};

const EXTENSIONS: Record<string, LangId> = {
  ".ts": "typescript",
  ".mts": "typescript",
  ".cts": "typescript",
  ".tsx": "tsx",
  ".js": "javascript",
  ".jsx": "javascript",
  ".mjs": "javascript",
  ".cjs": "javascript",
};

export function languageFor(path: string): LangId | undefined {
  if (path.endsWith(".d.ts") || /\.min\.js$/.test(path)) return undefined;
  return EXTENSIONS[extname(path).toLowerCase()];
}

export const SOURCE_EXTENSIONS = Object.keys(EXTENSIONS);

let initDone: Promise<void> | null = null;
const parsers = new Map<LangId, Promise<Parser>>();

/** One parser per language, created on first use and reused. */
export function parserFor(lang: LangId): Promise<Parser> {
  initDone ??= Parser.init();
  let p = parsers.get(lang);
  if (!p) {
    p = (async () => {
      await initDone;
      const language = await Language.load(GRAMMARS[lang]());
      const parser = new Parser();
      parser.setLanguage(language);
      return parser;
    })();
    parsers.set(lang, p);
  }
  return p;
}
