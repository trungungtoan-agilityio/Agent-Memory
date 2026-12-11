#!/usr/bin/env node
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { dbPath, ensureHome, loadSettings, workerUrl } from "./config.js";
import type { Store } from "./db/store.js";
import { ensureWorkerUp, HOOK_EVENTS, isWorkerUp, runHook, spawnWorker, type HookEvent } from "./hooks/client.js";
import type { CodeService } from "./code/service.js";
import type { CodeToolCaller } from "./mcp/code-tools.js";
import { projectFor } from "./project.js";
import type { Logger } from "./worker/processor.js";

// Heavy modules (tree-sitter, Anthropic SDK, MCP SDK) load only for the commands
// that need them, so hooks and the MCP server start fast and stay small.
async function lib() {
  const [service, impact, labeler, builder] = await Promise.all([
    import("./code/service.js"),
    import("./code/impact.js"),
    import("./code/labeler.js"),
    import("./context/builder.js"),
  ]);
  return { ...service, ...impact, ...labeler, ...builder };
}
const HEAVY = new Set(["context", "search", "index", "where", "info", "impact", "map", "feature", "glossary"]);

const USAGE = `agent-memory — persistent memory for Claude Code

Usage:
  agent-memory worker                 run the worker in the foreground
  agent-memory start | stop | status  manage the background worker
  agent-memory hook <event>           hook entry (${Object.keys(HOOK_EVENTS).join(", ")}); reads JSON on stdin
  agent-memory mcp                    run the MCP server on stdio
  agent-memory context [cwd]          print the context a new session would get
  agent-memory search <words…>        search observations of the current project
  agent-memory index [path]           index the code of a working tree (only changed files)
  agent-memory where <words…>         find where code lives in the current working tree
  agent-memory info <name>            a symbol: definition, members, uses, used by
  agent-memory impact <name|path>     what a change to this can break, and tests to run
  agent-memory history [feature|decision|bug] [words…]   features, decisions and bugs of this repository
  agent-memory sync                   read new commits of the default branch (merged features, fixed bugs)
  agent-memory export [dir]           write FEATURES.md, DECISIONS.md, BUGS.md (default: <repo>/.agentmem/docs)
  agent-memory forget|restore|pin|unpin <observation|item> <id>
  agent-memory team init|sync        share glossary, feature names and history in <repo>/.agentmem (commit it)
  agent-memory map [--label] [--all]  list features; --label names them with Claude (+ glossary)
  agent-memory feature <words…>       the feature these words are about (Vietnamese works)
  agent-memory glossary [term = code words, …]   list or add glossary entries
`;

const logger: Logger = {
  info: (m) => console.log(`${new Date().toISOString()} ${m}`),
  error: (m) => console.error(`${new Date().toISOString()} ERROR ${m}`),
};

async function openStore(): Promise<Store> {
  ensureHome();
  const { Store } = await import("./db/store.js");
  return new Store(dbPath());
}

async function runWorker(): Promise<void> {
  const [{ ClaudeCompressor }, { CodeRegistry }, { Processor }, { createWorker }, git, { History, formatItems }, { syncRepo }] = await Promise.all([
    import("./compress/compressor.js"),
    import("./code/registry.js"),
    import("./worker/processor.js"),
    import("./worker/server.js"),
    import("./code/git.js"),
    import("./history/history.js"),
    import("./history/git-sync.js"),
  ]);
  const { TeamFiles } = await import("./history/team.js");
  const settings = loadSettings();
  const home = ensureHome();
  const store = await openStore();
  const purged = store.purgeForgotten(30);
  if (purged) logger.info(`purged ${purged} things forgotten more than 30 days ago`);

  const registry = new CodeRegistry({ watch: true, maxFiles: settings.codeMap.maxFiles, onError: (m) => logger.error(m) });
  const codeFor = (cwd: string): CodeService | null => {
    try {
      const code = registry.get(cwd);
      if (!code) return null; // not a git working tree
      const root = code.root;
      // keep the index fresh in the background; the map given now is the last one built
      void code.ensureFresh().catch((err: Error) => logger.error(`index ${root}: ${err.message}`));
      return code;
    } catch (err) {
      logger.error(`code map for ${cwd}: ${(err as Error).message}`);
      return null;
    }
  };
  const processor = new Processor(store, new ClaudeCompressor(settings), settings, logger, {
    place: (s) => (s.root && s.repo_id ? { repoId: s.repo_id, root: s.root, branch: git.currentBranch(s.root), commit: git.headCommit(s.root) } : null),
    featureOf: (root, files) => registry.get(root)?.featureOf(files) ?? null,
    // team mode: every new or changed item is written to <repo>/.agentmem/history
    saved: (place, ids) => {
      const team = new TeamFiles(place.root);
      if (team.enabled()) team.exportFrom(new History(store.db), place.repoId, ids);
    },
  });
  const history = new History(store.db);
  const lastSync = new Map<string, number>();
  const server = createWorker(store, processor, settings, codeFor, {
    // new commits of the default branch: merged features and fixed bugs
    onSessionStart: (cwd) => {
      const root = git.gitTopLevel(cwd);
      if (!root || Date.now() - (lastSync.get(root) ?? 0) < 5 * 60_000) return;
      lastSync.set(root, Date.now());
      setImmediate(() => {
        try {
          const team = new TeamFiles(root);
          const id = git.repoId(root);
          if (team.enabled()) {
            const n = team.importInto(history, id); // what teammates committed
            if (n) logger.info(`team ${root}: ${n} items read from .agentmem`);
          }
          const r = syncRepo(history, root);
          if (team.enabled() && r.changed.length) team.exportFrom(history, id, r.changed);
          if (r.added) logger.info(`git sync ${root}: ${r.added} commits, ${r.merged} items merged/fixed`);
        } catch (err) {
          logger.error(`git sync ${root}: ${(err as Error).message}`);
        }
      });
    },
    history: (code, keys) =>
      keys
        .map((k) => {
          const items = history.list({ repoId: git.repoId(code.root), feature: k, limit: 8 });
          return items.length ? formatItems(items) : "";
        })
        .filter(Boolean)
        .join("\n\n"),
  });
  const pidFile = join(home, "worker.pid");

  server.on("error", (err: NodeJS.ErrnoException) => {
    if (err.code === "EADDRINUSE") logger.error(`port ${settings.port} is in use; is a worker already running?`);
    else logger.error(err.message);
    process.exit(1);
  });
  server.listen(settings.port, "127.0.0.1", () => {
    writeFileSync(pidFile, String(process.pid));
    logger.info(`worker listening on ${workerUrl(settings)}`);
    void processor.kick();
  });
  // Pick up leftovers (sessions that never sent an end event, retries).
  const sweep = setInterval(() => void processor.kick(), 60_000);

  const shutdown = () => {
    clearInterval(sweep);
    registry.close();
    server.close();
    store.close();
    rmSync(pidFile, { force: true });
    process.exit(0);
  };
  process.on("SIGINT", shutdown);
  process.on("SIGTERM", shutdown);
}

async function main(argv: string[]): Promise<void> {
  const [cmd, ...rest] = argv;
  const L = HEAVY.has(cmd ?? "") ? await lib() : null;
  switch (cmd) {
    case "worker":
      return runWorker();
    case "start": {
      const settings = loadSettings();
      if (await isWorkerUp(settings)) return console.log(`already running on ${workerUrl(settings)}`);
      spawnWorker();
      return console.log(`starting worker on ${workerUrl(settings)} (log: ${join(ensureHome(), "worker.log")})`);
    }
    case "stop": {
      const pidFile = join(ensureHome(), "worker.pid");
      if (!existsSync(pidFile)) return console.log("worker is not running");
      process.kill(Number(readFileSync(pidFile, "utf8")), "SIGTERM");
      return console.log("worker stopped");
    }
    case "status": {
      const settings = loadSettings();
      if (!(await isWorkerUp(settings))) return console.log("worker: not running");
      const stats = await (await fetch(`${workerUrl(settings)}/api/stats`)).json();
      return console.log(`worker: running on ${workerUrl(settings)}\n${JSON.stringify(stats, null, 2)}`);
    }
    case "hook": {
      const event = rest[0] as HookEvent;
      if (!(event in HOOK_EVENTS)) throw new Error(`unknown hook event: ${rest[0] ?? "(none)"}`);
      return runHook(event);
    }
    case "mcp": {
      // Code tools run in the shared worker (one index for every window and
      // worktree); this process stays small. Without a worker they run here.
      const settings = loadSettings();
      const cwd = process.cwd();
      let local: CodeService | null = null;
      const callCode: CodeToolCaller = async (name, args) => {
        if (process.env.AGENT_MEMORY_LOCAL_CODE !== "1" && (await ensureWorkerUp(settings))) {
          try {
            const res = await fetch(`${workerUrl(settings)}/code/tool`, {
              method: "POST",
              headers: { "content-type": "application/json" },
              body: JSON.stringify({ cwd, name, args }),
              signal: AbortSignal.timeout(120_000),
            });
            const out = (await res.json()) as { text?: string; error?: string };
            if (res.ok && typeof out.text === "string") return out.text;
            if (res.status !== 404) throw new Error(out.error ?? `worker answered ${res.status}`);
          } catch (err) {
            if ((err as Error).name !== "TypeError") throw err; // network errors fall through to local
          }
        }
        const [{ CodeService }, { runCodeTool }] = await Promise.all([import("./code/service.js"), import("./code/tools.js")]);
        return runCodeTool((local ??= new CodeService(cwd)), name, args);
      };
      const { runMcp } = await import("./mcp/server.js");
      return runMcp(await openStore(), callCode);
    }
    case "context": {
      const store = await openStore();
      console.log(L!.buildContext(store, projectFor(rest[0] ?? process.cwd()), loadSettings().context) || "(no memory yet)");
      return store.close();
    }
    case "search": {
      const store = await openStore();
      const found = store.searchObservations({ query: rest.join(" "), project: projectFor(process.cwd()) });
      for (const o of found) console.log(`#${o.id} [${o.type}] ${o.title}`);
      if (!found.length) console.log("nothing found");
      return store.close();
    }
    case "index": {
      const code = new L!.CodeService(rest[0] ?? process.cwd());
      const report = await code.refresh((done, total) => process.stderr.write(`\r${done}/${total} files`));
      process.stderr.write("\n");
      console.log(`${report.root}: ${report.files} files, ${report.parsed} parsed, ${report.removed} removed in ${report.ms} ms`);
      console.log(JSON.stringify(code.index.stats()));
      return code.close();
    }
    case "where": {
      const code = new L!.CodeService(process.cwd());
      await code.refresh();
      console.log(L!.formatHits(code.whereIs(rest.join(" "))));
      return code.close();
    }
    case "info": {
      const code = new L!.CodeService(process.cwd());
      await code.refresh();
      console.log(L!.formatInfo(code.info(rest.join(" "))));
      return code.close();
    }
    case "impact": {
      const code = new L!.CodeService(process.cwd());
      await code.refresh();
      console.log(L!.formatImpact(L!.impactOf(code.index, L!.resolveTargets(code.index, rest.join(" ")))));
      return code.close();
    }
    case "map": {
      const code = new L!.CodeService(process.cwd());
      await code.refresh();
      if (rest.includes("--label")) {
        const settings = loadSettings();
        const labeler = new L!.ClaudeLabeler({ ...settings, aliasLanguage: settings.codeMap.aliasLanguage });
        const r = await code.labelFeatures(labeler, { all: rest.includes("--all") });
        console.error(`labeled ${r.labeled} features, glossary +${r.glossaryAdded} (${code.glossary.file})`);
      }
      console.log(code.featureMap(100_000));
      return code.close();
    }
    case "feature": {
      const code = new L!.CodeService(process.cwd());
      await code.refresh();
      console.log(L!.formatFeatures(code.findFeature(rest.join(" "))));
      return code.close();
    }
    case "glossary": {
      const code = new L!.CodeService(process.cwd());
      const arg = rest.join(" ");
      if (arg.includes("=")) {
        const [term, words] = arg.split("=", 2) as [string, string];
        code.glossary.add([{ term: term.trim(), code: words.split(",").map((w) => w.trim()).filter(Boolean) }]);
      }
      console.log(code.glossary.all().map((e) => `${e.term}: ${e.code.join(", ")}`).join("\n") || "(empty)");
      console.error(`file: ${code.glossary.file}`);
      return code.close();
    }
    case "history":
    case "sync":
    case "export": {
      const [{ History, formatItems, exportMarkdown, ITEM_KINDS }, { syncRepo }, git] = await Promise.all([
        import("./history/history.js"),
        import("./history/git-sync.js"),
        import("./code/git.js"),
      ]);
      const root = git.gitTopLevel(process.cwd());
      if (!root) throw new Error("not inside a git working tree");
      const store = await openStore();
      const history = new History(store.db);
      const id = git.repoId(root);
      if (cmd === "sync") {
        const r = syncRepo(history, root);
        console.log(`${r.added} new commits, ${r.merged} items marked merged/fixed`);
      } else if (cmd === "export") {
        const dir = rest[0] ?? join(root, ".agentmem", "docs");
        const { mkdirSync } = await import("node:fs");
        mkdirSync(dir, { recursive: true });
        for (const [name, body] of Object.entries(exportMarkdown(history, id))) writeFileSync(join(dir, name), body);
        console.log(`wrote FEATURES.md, DECISIONS.md, BUGS.md to ${dir}`);
      } else {
        const kind = (ITEM_KINDS as readonly string[]).includes(rest[0] ?? "") ? (rest.shift() as (typeof ITEM_KINDS)[number]) : undefined;
        console.log(formatItems(history.list({ repoId: id, kind, query: rest.join(" ") || undefined }), history, true));
      }
      return store.close();
    }
    case "forget":
    case "restore":
    case "pin":
    case "unpin": {
      const kind = rest[0];
      const id = Number(rest[1]);
      if ((kind !== "observation" && kind !== "item") || !Number.isInteger(id)) throw new Error(`usage: agent-memory ${cmd} <observation|item> <id>`);
      const store = await openStore();
      const ok =
        cmd === "forget" ? store.forget(kind, id) : cmd === "restore" ? store.restore(kind, id) : store.setPinned(kind, id, cmd === "pin");
      console.log(ok ? `${cmd}: ${kind} #${id}` : `nothing changed: no such ${kind} #${id}`);
      if (ok && kind === "item") {
        const [{ History }, { TeamFiles }, git] = await Promise.all([import("./history/history.js"), import("./history/team.js"), import("./code/git.js")]);
        const root = git.gitTopLevel(process.cwd());
        const team = root ? new TeamFiles(root) : null;
        if (root && team?.enabled()) team.exportFrom(new History(store.db), git.repoId(root), [id]);
      }
      return store.close();
    }
    case "team": {
      const [{ History }, { TeamFiles }, { syncRepo }, git, { CodeService }] = await Promise.all([
        import("./history/history.js"),
        import("./history/team.js"),
        import("./history/git-sync.js"),
        import("./code/git.js"),
        import("./code/service.js"),
      ]);
      const root = git.gitTopLevel(process.cwd());
      if (!root) throw new Error("not inside a git working tree");
      const team = new TeamFiles(root);
      const store = await openStore();
      const history = new History(store.db);
      const id = git.repoId(root);
      if (rest[0] === "init") {
        const personal = new CodeService(root); // its glossary file is the personal one until .agentmem exists
        const entries = personal.glossary.all();
        const labels = Object.fromEntries(
          personal.features().filter((f) => f.labeled_at != null).map((f) => [f.key, { name: f.name, aliases: f.aliases, summary: f.summary }]),
        );
        team.init();
        const { Glossary } = await import("./code/glossary.js");
        const shared = new Glossary(join(team.dir, "glossary.yml"));
        shared.add(entries);
        if (!entries.length) shared.save();
        if (Object.keys(labels).length) team.writeFeatures(labels);
        const n = team.exportFrom(history, id);
        personal.close();
        console.log(`created ${team.dir}: ${entries.length} glossary entries, ${Object.keys(labels).length} feature names, ${n} history items. Commit it.`);
      } else if (rest[0] === "sync") {
        if (!team.enabled()) throw new Error("no .agentmem folder here; run: agent-memory team init");
        const read = team.importInto(history, id);
        const r = syncRepo(history, root);
        const written = team.exportFrom(history, id);
        console.log(`read ${read} items, ${r.added} new commits (${r.merged} merged/fixed), wrote ${written} items`);
      } else {
        throw new Error("usage: agent-memory team init|sync");
      }
      return store.close();
    }
    default:
      process.stdout.write(USAGE);
      if (cmd && cmd !== "help" && cmd !== "--help") process.exitCode = 1;
  }
}

main(process.argv.slice(2)).catch((err: Error) => {
  console.error(`agent-memory: ${err.message}`);
  process.exit(1);
});
