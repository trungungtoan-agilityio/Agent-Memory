import { readFileSync } from "node:fs";

/**
 * The process id of the Claude Code instance that started this process.
 * Hooks and the MCP server are both its children (hooks sometimes through a
 * shell), so this id ties an MCP call to the session the hooks reported.
 * On Linux the ancestry is read from /proc; elsewhere the parent is used.
 */
export function claudePid(): number {
  let pid = process.ppid;
  if (process.platform !== "linux") return pid;
  for (let i = 0; i < 5 && pid > 1; i++) {
    try {
      const cmd = readFileSync(`/proc/${pid}/cmdline`, "utf8").replace(/\0/g, " ");
      if (/claude/i.test(cmd)) return pid;
      const stat = readFileSync(`/proc/${pid}/stat`, "utf8");
      const ppid = Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[1]);
      if (!ppid) break;
      pid = ppid;
    } catch {
      break;
    }
  }
  return process.ppid;
}
