// For each call expression in a TS project: the file and line of the declaration the
// compiler resolves it to (project files only). Output: JSON lines {file,line,callee,decl_file,decl_line}
const ts = require("typescript"), path = require("path");
const [tsconfig, root] = process.argv.slice(2);
const cfg = ts.getParsedCommandLineOfConfigFile(tsconfig, {}, { ...ts.sys, onUnRecoverableConfigFileDiagnostic: () => {} });
const program = ts.createProgram({ rootNames: cfg.fileNames, options: { ...cfg.options, noEmit: true } });
const checker = program.getTypeChecker();
const rel = f => path.relative(root, f).split(path.sep).join("/");
for (const sf of program.getSourceFiles()) {
  if (sf.isDeclarationFile || sf.fileName.includes("node_modules") || !sf.fileName.startsWith(root)) continue;
  const visit = n => {
    if (ts.isCallExpression(n) || ts.isNewExpression(n)) {
      const e = n.expression;
      const nameNode = ts.isPropertyAccessExpression(e) ? e.name : e;
      let sym = checker.getSymbolAtLocation(nameNode);
      if (sym && sym.flags & ts.SymbolFlags.Alias) { try { sym = checker.getAliasedSymbol(sym); } catch {} }
      const d = sym && sym.declarations && sym.declarations[0];
      if (d) {
        const df = d.getSourceFile().fileName;
        if (!df.includes("node_modules") && !d.getSourceFile().isDeclarationFile && df.startsWith(root)) {
          const line = sf.getLineAndCharacterOfPosition(n.getStart()).line + 1;
          const dline = d.getSourceFile().getLineAndCharacterOfPosition(d.getStart()).line + 1;
          let k = ts.SyntaxKind[d.kind]; let p = d.parent; let depth = 0; while (p && !ts.isSourceFile(p)) { if (ts.isFunctionLike(p)) depth++; p = p.parent; } console.log(JSON.stringify({ file: rel(sf.fileName), line, callee: nameNode.getText(), decl_file: rel(df), decl_line: dline, decl_kind: k, nested: depth > 0 }));
        }
      }
    }
    ts.forEachChild(n, visit);
  };
  visit(sf);
}
