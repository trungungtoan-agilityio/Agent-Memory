import { spawn } from "node:child_process";
import { openSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { claudePid } from "../claude-pid.js";
import { ensureHome, loadSettings, workerUrl, type Settings } from "../config.js";

export const HOOK_EVENTS = {
  "session-start": "/events/session-start",
  prompt: "/events/prompt",
  tool: "/events/tool",
  "session-end": "/events/session-end",
  "pre-tool": "/events/pre-tool",
  stop: "/events/stop",
} as const;
export type HookEvent = keyof typeof HOOK_EVENTS;

const CLI = fileURLToPath(new URL("../cli.js", import.meta.url));

async function post(url: string, body: string, timeoutMs: number): Promise<Response> {
  return fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body,
    signal: AbortSignal.timeout(timeoutMs),
  });
}

/** Start the worker if it is not running; true once it answers. */
export async function ensureWorkerUp(settings: Settings, waitMs = 20_000): Promise<boolean> {
  return ensureWorker(settings, waitMs);
}

export async function isWorkerUp(settings: Settings, timeoutMs = 1500): Promise<boolean> {
  try {
    const res = await fetch(`${workerUrl(settings)}/health`, { signal: AbortSignal.timeout(timeoutMs) });
    return res.ok;
  } catch {
    return false;
  }
}

/** Start the worker in the background, detached from this process. */
export function spawnWorker(): void {
  const dir = ensureHome();
  const log = openSync(join(dir, "worker.log"), "a");
  const child = spawn(process.execPath, ["--no-warnings", CLI, "worker"], {
    detached: true,
    stdio: ["ignore", log, log],
    env: process.env,
  });
  child.unref();
}

/** Start the worker if needed and wait for it (a cold start takes a few seconds on a slow machine). */
async function ensureWorker(settings: Settings, waitMs = 8000): Promise<boolean> {
  if (await isWorkerUp(settings)) return true;
  spawnWorker();
  const until = Date.now() + waitMs;
  while (Date.now() < until) {
    await new Promise((r) => setTimeout(r, 150));
    if (await isWorkerUp(settings)) return true;
  }
  return false;
}

/** Add the Claude Code process id so the worker can tie MCP calls to this session. */
function withClaudePid(raw: string): string {
  try {
    const payload = JSON.parse(raw) as Record<string, unknown>;
    if (payload && typeof payload === "object") return JSON.stringify({ ...payload, _claude_pid: claudePid() });
  } catch {
    /* not JSON: pass it on as is; the worker will answer 400 */
  }
  return raw;
}

async function readStdin(): Promise<string> {
  if (process.stdin.isTTY) return "{}";
  const chunks: Buffer[] = [];
  for await (const chunk of process.stdin) chunks.push(chunk as Buffer);
  return Buffer.concat(chunks).toString("utf8") || "{}";
}

/**
 * Entry point of every Claude Code hook. It must be fast and must never break
 * the user's session: every failure is logged to stderr and the hook exits 0.
 */
export async function runHook(event: HookEvent): Promise<void> {
  try {
    const settings = loadSettings();
    const body = withClaudePid(await readStdin());
    if (!(await ensureWorker(settings))) {
      process.stderr.write("agent-memory: worker is not running; event dropped\n");
      return;
    }
    // SessionStart waits for the context; the others hand off and return.
    const res = await post(`${workerUrl(settings)}${HOOK_EVENTS[event]}`, body, event === "session-start" ? 8000 : 5000);
    if (!res.ok) {
      process.stderr.write(`agent-memory: worker answered ${res.status}: ${await res.text()}\n`);
      return;
    }
    if (event === "pre-tool") {
      const { output } = (await res.json()) as { output: unknown };
      if (output) process.stdout.write(JSON.stringify(output));
      return;
    }
    if (event === "session-start") {
      const { context } = (await res.json()) as { context: string };
      if (context) {
        process.stdout.write(
          JSON.stringify({ hookSpecificOutput: { hookEventName: "SessionStart", additionalContext: context } }),
        );
      }
    }
  } catch (err) {
    process.stderr.write(`agent-memory: ${(err as Error).message}\n`);
  }
}
