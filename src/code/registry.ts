import { watch, type FSWatcher } from "node:fs";
import { ParseCache } from "./cache.js";
import { gitTopLevel } from "./git.js";
import { CodeService } from "./service.js";

export interface RegistryOptions {
  /** Refuse to index working trees with more source files than this. */
  maxFiles?: number;
  home?: string;
  /** Watch working trees for changes (re-index soon after a save). */
  watch?: boolean;
  /** Close a working tree's index after this long without use. */
  idleMs?: number;
  onError?: (msg: string) => void;
}

const IGNORED = /(^|\/)(node_modules|\.git|dist|build|out|coverage|\.next|\.turbo|\.cache)(\/|$)/;

/**
 * Every working tree the worker serves, in one process: one index each, one
 * parse cache for all, one watcher each. Sessions in many windows or
 * worktrees share this instead of each running its own indexer.
 */
export class CodeRegistry {
  private readonly services = new Map<string, CodeService>();
  private readonly watchers = new Map<string, FSWatcher>();
  private readonly timers = new Map<string, NodeJS.Timeout>();
  readonly cache: ParseCache;
  private readonly sweep: NodeJS.Timeout;

  constructor(private readonly opts: RegistryOptions = {}) {
    this.cache = new ParseCache(ParseCache.defaultPath(opts.home));
    this.sweep = setInterval(() => this.closeIdle(), 60_000);
    this.sweep.unref();
  }

  /**
   * The service for the git working tree holding `cwd`, opened on first use;
   * null outside a git working tree (a home or temp folder is never indexed).
   */
  get(cwd: string): CodeService | null {
    const root = gitTopLevel(cwd);
    if (!root) return null;
    let code = this.services.get(root);
    if (!code) {
      code = new CodeService(root, this.opts.home, { cache: this.cache, maxFiles: this.opts.maxFiles });
      this.services.set(root, code);
      if (this.opts.watch) this.watchRoot(code);
    }
    code.lastUsed = Date.now();
    return code;
  }

  /** Working trees currently open, with the repository each belongs to. */
  list(): { root: string; repo: string; lastUsed: number }[] {
    return [...this.services.values()].map((c) => ({ root: c.root, repo: c.repo, lastUsed: c.lastUsed }));
  }

  private watchRoot(code: CodeService): void {
    try {
      const w = watch(code.root, { recursive: true }, (_event, file) => {
        if (!file || IGNORED.test(String(file))) return;
        code.dirty = true;
        clearTimeout(this.timers.get(code.root));
        // re-index shortly after the last change of a burst (save, git checkout)
        this.timers.set(
          code.root,
          setTimeout(() => void code.ensureFresh().catch((e: Error) => this.opts.onError?.(`index ${code.root}: ${e.message}`)), 1500),
        );
      });
      w.on("error", (e) => this.opts.onError?.(`watch ${code.root}: ${e.message}`));
      this.watchers.set(code.root, w);
    } catch (e) {
      this.opts.onError?.(`watch ${code.root}: ${(e as Error).message}`); // e.g. too many watches: requests still refresh
    }
  }

  closeIdle(idleMs = this.opts.idleMs ?? 30 * 60_000): number {
    let closed = 0;
    for (const [root, code] of this.services) {
      if (Date.now() - code.lastUsed < idleMs) continue;
      this.watchers.get(root)?.close();
      this.watchers.delete(root);
      clearTimeout(this.timers.get(root));
      code.close();
      this.services.delete(root);
      closed++;
    }
    return closed;
  }

  close(): void {
    clearInterval(this.sweep);
    this.closeIdle(-1);
    this.cache.close();
  }
}
