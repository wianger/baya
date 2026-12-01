/**
 * Disk persistence for native headless ACP sessions (`~/.baya/headless-sessions.json`)
 * so sessions survive Host restarts and lazily resume via `session/load`.
 */
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { writeFileAtomicSync } from "../atomic_file.ts";
import { BAYA_HOME } from "../config.ts";

export interface PersistedHeadlessSession {
  id: string;
  cwd: string;
  agent: string;
  title: string | null;
  agentSessionId: string | null;
  createdAt: number;
  updatedAt: number;
}

const MAX_PERSISTED = 100;

export function headlessStorePath(): string {
  return join(BAYA_HOME, "headless-sessions.json");
}

export function loadHeadlessSessions(path = headlessStorePath()): PersistedHeadlessSession[] {
  if (!existsSync(path)) return [];
  try {
    const raw = JSON.parse(readFileSync(path, "utf8")) as unknown;
    if (!Array.isArray(raw)) return [];
    const out: PersistedHeadlessSession[] = [];
    for (const item of raw) {
      if (!item || typeof item !== "object") continue;
      const rec = item as Record<string, unknown>;
      if (
        typeof rec["id"] === "string" &&
        typeof rec["cwd"] === "string" &&
        typeof rec["agent"] === "string"
      ) {
        out.push({
          id: rec["id"],
          cwd: rec["cwd"],
          agent: rec["agent"],
          title: typeof rec["title"] === "string" ? rec["title"] : null,
          agentSessionId: typeof rec["agentSessionId"] === "string" ? rec["agentSessionId"] : null,
          createdAt: typeof rec["createdAt"] === "number" ? rec["createdAt"] : Date.now(),
          updatedAt: typeof rec["updatedAt"] === "number" ? rec["updatedAt"] : Date.now(),
        });
      }
    }
    return out.sort((a, b) => b.updatedAt - a.updatedAt).slice(0, MAX_PERSISTED);
  } catch {
    return [];
  }
}

export function saveHeadlessSessions(
  sessions: PersistedHeadlessSession[],
  path = headlessStorePath(),
): void {
  const trimmed = [...sessions].sort((a, b) => b.updatedAt - a.updatedAt).slice(0, MAX_PERSISTED);
  writeFileAtomicSync(path, `${JSON.stringify(trimmed, null, 2)}\n`, 0o600);
}
