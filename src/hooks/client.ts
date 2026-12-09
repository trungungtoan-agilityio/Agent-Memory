import { spawn } from "node:child_process";
import { openSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { ensureHome, loadSettings, workerUrl, type Settings } from "../config.js";

export const HOOK_EVENTS = {
  "session-start": "/events/session-start",
  prompt: "/events/prompt",
  tool: "/events/tool",
  "session-end": "/events/session-end",
  "pre-tool": "/events/pre-tool",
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

export async function isWorkerUp(settings: Settings, timeoutMs = 300): Promise<boolean> {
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

async function ensureWorker(settings: Settings): Promise<boolean> {
  if (await isWorkerUp(settings)) return true;
  spawnWorker();
  for (let i = 0; i < 20; i++) {
    await new Promise((r) => setTimeout(r, 150));
    if (await isWorkerUp(settings)) return true;
  }
  return false;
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
    const body = await readStdin();
    if (!(await ensureWorker(settings))) {
      process.stderr.write("recall-mem: worker is not running; event dropped\n");
      return;
    }
    // SessionStart waits for the context; the others hand off and return.
    const res = await post(`${workerUrl(settings)}${HOOK_EVENTS[event]}`, body, event === "session-start" ? 5000 : 2000);
    if (!res.ok) {
      process.stderr.write(`recall-mem: worker answered ${res.status}: ${await res.text()}\n`);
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
    process.stderr.write(`recall-mem: ${(err as Error).message}\n`);
  }
}
