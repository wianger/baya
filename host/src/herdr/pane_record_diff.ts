/**
 * Record path resolution and incremental diff/deduplication state for `PaneSession`.
 */
import { agyHasUserSteps, agyIsSubagent } from "./agy.ts";
import type { PaneAgent } from "./app.ts";
import { words } from "./pane_helpers.ts";
import {
  extractTextKey,
  SENT_TEXT_LIMIT,
  SHOWN_LIMIT,
  trimOldest,
  updateDigest,
} from "./pane_replay.ts";
import { agentFamily, locateRecord, recordsIn, type Update } from "./records.ts";

export function resolvePaneRecordPath(options: {
  pane: PaneAgent;
  currentPath: string | null;
  knownRecord: string | undefined;
  since: number;
  excludedRecords: ReadonlySet<string>;
  claimedRecords: (() => ReadonlySet<string>) | undefined;
}): string | null {
  const { pane, currentPath, knownRecord, since, excludedRecords, claimedRecords } = options;
  const claimed = claimedRecords?.() ?? new Set<string>();
  const isClaimedByOther = (candidate: string) =>
    candidate !== currentPath && claimed.has(candidate);
  const isAvailable = (candidate: string, at: number) =>
    at >= since && !excludedRecords.has(candidate) && !isClaimedByOther(candidate);

  const session = pane.session;
  let path: string | null = null;
  if (session?.kind === "path") path = session.value;
  else if (session?.kind === "id") path = locateRecord(pane.agent, session.value, pane.cwd);
  else if (knownRecord) path = locateRecord(pane.agent, knownRecord, pane.cwd);
  else if (pane.turn === 0 && pane.status !== "working") {
    path = null;
  } else if (agentFamily(pane.agent)) {
    const candidate = recordsIn(pane.agent, pane.cwd).find((r) => isAvailable(r.path, r.at));
    path = candidate?.path ?? null;
  }
  if (path && agentFamily(pane.agent) === "agy" && agyIsSubagent(path)) {
    const mainRecord = recordsIn(pane.agent, pane.cwd).find(
      (r) => isAvailable(r.path, r.at) && agyHasUserSteps(r.path),
    );
    if (mainRecord) path = mainRecord.path;
  }
  return path;
}

/** Tracks already-emitted non-text digests and cumulative text per messageId. */
export class PaneDiffState {
  readonly shown = new Set<string>();
  readonly sentTextById = new Map<string, string>();

  clear(): void {
    this.shown.clear();
    this.sentTextById.clear();
  }

  markSent(update: Update, counts: Map<string, number>, cap = SHOWN_LIMIT): void {
    const t = extractTextKey(update, counts);
    if (t) {
      this.sentTextById.set(t.key, t.text);
      trimOldest(this.sentTextById, Math.max(SENT_TEXT_LIMIT, cap));
      return;
    }
    this.shown.add(updateDigest(update));
    trimOldest(this.shown, Math.max(SHOWN_LIMIT, cap));
  }

  diffUpdate(update: Update, counts: Map<string, number>, cap = SHOWN_LIMIT): Update | null {
    const t = extractTextKey(update, counts);
    if (t) {
      const prev = this.sentTextById.get(t.key);
      if (prev === t.text) return null;
      this.sentTextById.set(t.key, t.text);
      trimOldest(this.sentTextById, Math.max(SENT_TEXT_LIMIT, cap));
      if (prev !== undefined && t.text.startsWith(prev)) {
        const delta = t.text.slice(prev.length);
        if (!delta) return null;
        return { ...update, content: { ...t.content, text: delta } };
      }
      return update;
    }
    const key = updateDigest(update);
    if (this.shown.has(key)) return null;
    this.shown.add(key);
    trimOldest(this.shown, Math.max(SHOWN_LIMIT, cap));
    return update;
  }
}

export function buildQueueUpdate(
  queued: readonly { id: string; text: string }[],
  agentQueue: readonly string[],
): Update {
  const mine = new Set(queued.map((q) => words(q.text)));
  const items = [
    ...queued.map(({ id, text }) => ({ id, text })),
    ...agentQueue
      .filter((text) => !mine.has(words(text)))
      .map((text) => ({ id: `queue:${words(text)}`, text })),
  ];
  return { sessionUpdate: "queue_update", queued: items } as Update;
}
