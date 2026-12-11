import type { Node, Tree } from "web-tree-sitter";

/**
 * Turns one parsed file into symbols (what it defines) and edges (what it
 * uses). Works on the TypeScript, TSX and JavaScript grammars, whose node
 * types are shared for everything handled here.
 */

/** Bump when extract() output changes: cached parses and indexes are rebuilt. */
export const EXTRACT_VERSION = 2;

export type SymbolKind =
  | "function"
  | "class"
  | "method"
  | "interface"
  | "type"
  | "enum"
  | "variable"
  | "component"
  | "route"
  | "test"
  | "file";

export type EdgeKind =
  | "import" // target = imported name ("default", "*" or the name), module = specifier
  | "call" // target = called function/method name
  | "new" // target = constructed class
  | "render" // target = JSX component name
  | "extends" // target = base class or interface
  | "emit" // target = event name
  | "listen" // target = event name
  | "handles"; // route → handler; target = handler name

export interface ExtractedSymbol {
  parent: number | null; // index into symbols
  name: string;
  qualname: string;
  kind: SymbolKind;
  exported: boolean;
  start: number; // 1-based lines
  end: number;
  signature: string;
  doc: string;
}

export interface ExtractedEdge {
  from: number | null; // index into symbols; null = file level
  kind: EdgeKind;
  target: string;
  module: string | null;
  line: number;
}

export interface Extraction {
  symbols: ExtractedSymbol[];
  edges: ExtractedEdge[];
}

const EMIT = new Set(["emit", "emitAsync", "publish", "dispatch", "trigger", "broadcast", "fire"]);
const LISTEN = new Set(["on", "once", "addListener", "subscribe", "addEventListener", "listen", "handle"]);
const HTTP = new Set(["get", "post", "put", "patch", "delete", "options", "head", "all"]);
const ROUTERS = /^(app|router|server|api|fastify|routes?|r)$/i;
const TEST_FNS = new Set(["describe", "it", "test", "suite", "context"]);
const NEST_ROUTE = new Set(["Get", "Post", "Put", "Patch", "Delete", "Options", "Head", "All"]);
const NEST_LISTEN = new Set(["OnEvent", "EventPattern", "MessagePattern", "Subscribe", "Process"]);

const line = (n: Node) => n.startPosition.row + 1;
const endLine = (n: Node) => n.endPosition.row + 1;
const isPascal = (s: string) => /^[A-Z][A-Za-z0-9]*$/.test(s);

function stringValue(n: Node | null | undefined): string | null {
  if (!n) return null;
  if (n.type === "string") return n.text.slice(1, -1);
  if (n.type === "template_string" && !n.text.includes("${")) return n.text.slice(1, -1);
  return null;
}

function firstLine(text: string, max = 200): string {
  const one = text.split("\n")[0]!.trim();
  return one.length > max ? `${one.slice(0, max - 1)}…` : one;
}

function signatureOf(node: Node): string {
  const body = node.childForFieldName("body");
  const text = body ? node.text.slice(0, body.startIndex - node.startIndex) : node.text;
  return firstLine(text.replace(/\s+/g, " "));
}

function docOf(node: Node): string {
  let target: Node | null = node;
  if (target.parent?.type === "export_statement") target = target.parent;
  const prev = target.previousNamedSibling;
  if (!prev || prev.type !== "comment") return "";
  if (line(target) - endLine(prev) > 1) return "";
  return prev.text
    .replace(/^\/\*\*?|\*\/$/g, "")
    .replace(/^\s*(\*|\/\/)\s?/gm, "")
    .trim()
    .slice(0, 400);
}

function containsJsx(node: Node): boolean {
  return node.descendantsOfType(["jsx_element", "jsx_self_closing_element", "jsx_fragment"]).length > 0;
}

/** Name of what is being called: `foo()` → foo, `a.b.foo()` → foo. */
function calleeName(fn: Node): { name: string; object: string | null } | null {
  if (fn.type === "identifier") return { name: fn.text, object: null };
  if (fn.type === "member_expression") {
    const prop = fn.childForFieldName("property");
    const obj = fn.childForFieldName("object");
    if (prop) return { name: prop.text, object: obj ? obj.text : null };
  }
  return null;
}

function decoratorCall(dec: Node): { name: string; arg: string | null } | null {
  const expr = dec.namedChildren[0];
  if (!expr) return null;
  if (expr.type === "call_expression") {
    const fn = expr.childForFieldName("function");
    const args = expr.childForFieldName("arguments");
    return { name: fn?.text ?? "", arg: stringValue(args?.namedChildren[0]) };
  }
  return { name: expr.text, arg: null };
}

export function extract(tree: Tree): Extraction {
  const symbols: ExtractedSymbol[] = [];
  const edges: ExtractedEdge[] = [];
  const testTitles: string[] = [];

  const addSymbol = (s: Omit<ExtractedSymbol, "qualname"> & { qualname?: string }): number => {
    const parentName = s.parent != null ? symbols[s.parent]!.qualname : "";
    symbols.push({ ...s, qualname: s.qualname ?? (parentName ? `${parentName}.${s.name}` : s.name) });
    return symbols.length - 1;
  };
  const addEdge = (from: number | null, kind: EdgeKind, target: string, n: Node, module: string | null = null) => {
    if (target) edges.push({ from, kind, target, module, line: line(n) });
  };
  const isExported = (n: Node) => n.parent?.type === "export_statement";

  const decoratorsBefore = (n: Node): Node[] => {
    const out: Node[] = [];
    for (const c of n.children) if (c?.type === "decorator") out.push(c);
    let prev = n.previousNamedSibling;
    while (prev && prev.type === "decorator") {
      out.push(prev);
      prev = prev.previousNamedSibling;
    }
    if (n.parent?.type === "export_statement") {
      for (const c of n.parent.children) if (c?.type === "decorator") out.push(c);
    }
    return out;
  };

  let classPrefix: string | null = null; // Nest @Controller prefix of the class being walked

  const visit = (node: Node, scope: number | null): void => {
    let nextScope = scope;
    switch (node.type) {
      case "import_statement": {
        const source = stringValue(node.childForFieldName("source"));
        if (!source) break;
        const clause = node.children.find((c) => c?.type === "import_clause");
        if (!clause) addEdge(null, "import", "*", node, source);
        for (const c of clause?.namedChildren ?? []) {
          if (!c) continue;
          if (c.type === "identifier") addEdge(null, "import", "default", node, source);
          else if (c.type === "namespace_import") addEdge(null, "import", "*", node, source);
          else if (c.type === "named_imports")
            for (const spec of c.namedChildren) {
              const name = spec?.childForFieldName("name")?.text;
              if (name) addEdge(null, "import", name, node, source);
            }
        }
        return;
      }
      case "export_statement": {
        const source = stringValue(node.childForFieldName("source"));
        if (source) {
          addEdge(null, "import", "*", node, source); // re-export
          return;
        }
        break;
      }
      case "function_declaration":
      case "generator_function_declaration": {
        const name = node.childForFieldName("name")?.text;
        if (name) {
          const kind = isPascal(name) && containsJsx(node) ? "component" : "function";
          nextScope = addSymbol({
            parent: scope, name, kind, exported: isExported(node),
            start: line(node), end: endLine(node), signature: signatureOf(node), doc: docOf(node),
          });
        }
        break;
      }
      case "class_declaration":
      case "abstract_class_declaration":
      case "class": {
        const name = node.childForFieldName("name")?.text;
        if (!name) break;
        nextScope = addSymbol({
          parent: scope, name, kind: "class", exported: isExported(node),
          start: line(node), end: endLine(node), signature: signatureOf(node), doc: docOf(node),
        });
        const heritage = node.children.find((c) => c?.type === "class_heritage");
        for (const id of heritage?.descendantsOfType(["identifier", "type_identifier"]) ?? []) {
          if (id && id.parent?.type !== "type_arguments") addEdge(nextScope, "extends", id.text, id);
        }
        const prev = classPrefix;
        classPrefix = null;
        for (const d of decoratorsBefore(node)) {
          const call = decoratorCall(d);
          if (call?.name === "Controller") classPrefix = call.arg ?? "";
        }
        for (const child of node.namedChildren) if (child) visit(child, nextScope);
        classPrefix = prev;
        return;
      }
      case "method_definition":
      case "public_field_definition": {
        const nameNode = node.childForFieldName("name") ?? node.childForFieldName("property");
        const value = node.childForFieldName("value");
        if (node.type === "public_field_definition" && !(value && /function|arrow_function/.test(value.type))) break;
        const name = nameNode?.text;
        if (!name) break;
        nextScope = addSymbol({
          parent: scope, name, kind: "method", exported: false,
          start: line(node), end: endLine(node), signature: signatureOf(node), doc: docOf(node),
        });
        for (const d of decoratorsBefore(node)) {
          const call = decoratorCall(d);
          if (!call) continue;
          if (NEST_ROUTE.has(call.name)) {
            const path = `/${[classPrefix ?? "", call.arg ?? ""].filter(Boolean).join("/")}`.replace(/\/+/g, "/");
            const route = addSymbol({
              parent: null, name: `${call.name.toUpperCase()} ${path}`, kind: "route", exported: false,
              start: line(d), end: endLine(node), signature: firstLine(d.text), doc: "",
            });
            addEdge(route, "handles", symbols[nextScope]!.qualname, d);
          } else if (NEST_LISTEN.has(call.name) && call.arg) {
            addEdge(nextScope, "listen", call.arg, d);
          }
        }
        break;
      }
      case "interface_declaration":
      case "type_alias_declaration":
      case "enum_declaration": {
        const name = node.childForFieldName("name")?.text;
        if (name) {
          const kind = node.type === "interface_declaration" ? "interface" : node.type === "enum_declaration" ? "enum" : "type";
          addSymbol({
            parent: scope, name, kind, exported: isExported(node),
            start: line(node), end: endLine(node), signature: firstLine(node.text), doc: docOf(node),
          });
        }
        if (node.type === "interface_declaration") {
          const ext = node.children.find((c) => c?.type === "extends_type_clause");
          for (const id of ext?.descendantsOfType("type_identifier") ?? []) if (id) addEdge(scope, "extends", id.text, id);
        }
        return;
      }
      case "variable_declarator": {
        const name = node.childForFieldName("name");
        const value = node.childForFieldName("value");
        if (name?.type !== "identifier") break;
        const decl = node.parent;
        const exported = decl?.parent?.type === "export_statement";
        const topLevel = decl?.parent?.type === "program" || exported;
        const fnLike = value && /^(arrow_function|function_expression|function)$/.test(value.type);
        const wrapped =
          value?.type === "call_expression" &&
          value.childForFieldName("arguments")?.namedChildren.some((a) => a && /arrow_function|function/.test(a.type));
        if (fnLike || (wrapped && isPascal(name.text))) {
          const kind = isPascal(name.text) && value && containsJsx(value) ? "component" : "function";
          nextScope = addSymbol({
            parent: scope, name: name.text, kind, exported,
            start: line(node), end: endLine(node), signature: signatureOf(value!.type === "call_expression" ? node : value!), doc: docOf(decl ?? node),
          });
        } else if (topLevel && scope === null && exported) {
          // e.g. `export const customersRouter = createTRPCRouter({ ... })`: its members nest under it
          nextScope = addSymbol({
            parent: null, name: name.text, kind: "variable", exported,
            start: line(node), end: endLine(node), signature: firstLine(node.text), doc: docOf(decl ?? node),
          });
        }
        if (value?.type === "call_expression" && value.childForFieldName("function")?.text === "require") {
          const mod = stringValue(value.childForFieldName("arguments")?.namedChildren[0]);
          if (mod) addEdge(null, "import", "default", node, mod);
        }
        break;
      }
      case "pair": {
        // object members that are functions: { upsert: protectedProcedure.input(s).mutation(async () => …) },
        // { onClick: () => … }, reducers, handlers, route maps
        const key = node.childForFieldName("key");
        const value = node.childForFieldName("value");
        const name = key?.type === "string" ? stringValue(key) : key?.type === "property_identifier" ? key.text : null;
        const fnValue =
          value &&
          (/^(arrow_function|function_expression|function)$/.test(value.type) ||
            (value.type === "call_expression" &&
              value.childForFieldName("arguments")?.namedChildren.some((a) => a && /^(arrow_function|function_expression|function)$/.test(a.type))));
        if (name && fnValue && /^[A-Za-z_$][\w$]*$/.test(name)) {
          nextScope = addSymbol({
            parent: scope, name, kind: "method", exported: false,
            start: line(node), end: endLine(node), signature: firstLine(node.text, 160), doc: docOf(node),
          });
        }
        break;
      }
      case "call_expression": {
        const fn = node.childForFieldName("function");
        const args = node.childForFieldName("arguments")?.namedChildren.filter((a): a is Node => a != null) ?? [];
        const callee = fn ? calleeName(fn) : null;
        if (!callee) break;
        const first = stringValue(args[0]);
        // tests: describe("…", …), it.only("…", …)
        const testFn = callee.object && TEST_FNS.has(callee.object) ? callee.object : callee.name;
        if (TEST_FNS.has(testFn) && first !== null && (callee.object === null || TEST_FNS.has(callee.object))) {
          testTitles.push(first);
          const idx = addSymbol({
            parent: scope, name: first, qualname: testTitles.join(" > "), kind: "test", exported: false,
            start: line(node), end: endLine(node), signature: firstLine(node.text, 120), doc: "",
          });
          for (const a of args.slice(1)) visit(a, idx);
          testTitles.pop();
          return;
        }
        // routes: app.get("/x", handler)
        if (callee.object && ROUTERS.test(callee.object.split(".").pop()!) && HTTP.has(callee.name) && first?.startsWith("/")) {
          const route = addSymbol({
            parent: null, name: `${callee.name.toUpperCase()} ${first}`, kind: "route", exported: false,
            start: line(node), end: endLine(node), signature: firstLine(node.text, 120), doc: "",
          });
          const handler = args[args.length - 1];
          if (handler && (handler.type === "identifier" || handler.type === "member_expression")) {
            addEdge(route, "handles", calleeName(handler)?.name ?? handler.text, handler);
          }
          for (const a of args.slice(1)) visit(a, route);
          return;
        }
        // events
        if (callee.object && (EMIT.has(callee.name) || LISTEN.has(callee.name))) {
          let event = first;
          if (event === null && args[0]?.type === "object") {
            const typeProp = args[0].namedChildren.find((p) => p?.type === "pair" && p.childForFieldName("key")?.text === "type");
            event = stringValue(typeProp?.childForFieldName("value"));
          }
          if (event !== null) addEdge(scope, EMIT.has(callee.name) ? "emit" : "listen", event, node);
        }
        if (callee.name !== "require") addEdge(scope, "call", callee.name, node);
        break;
      }
      case "new_expression": {
        const ctor = node.childForFieldName("constructor");
        const c = ctor ? calleeName(ctor) : null;
        if (c) addEdge(scope, "new", c.name, node);
        break;
      }
      case "jsx_opening_element":
      case "jsx_self_closing_element": {
        const name = node.childForFieldName("name")?.text ?? "";
        const last = name.split(".").pop() ?? "";
        if (isPascal(last)) addEdge(scope, "render", last, node);
        break;
      }
    }
    for (const child of node.namedChildren) if (child) visit(child, nextScope);
  };

  visit(tree.rootNode, null);
  return { symbols, edges };
}

/** True for files that hold tests. */
export function isTestPath(path: string): boolean {
  return /(^|\/)(__tests__|tests?|spec|e2e)\//.test(path) || /\.(test|spec|e2e)\.[cm]?[jt]sx?$/.test(path);
}
