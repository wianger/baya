/**
 * What each agent can give Baya, in the order it is preferred.
 *
 * The product bet is that a conversation keeps running in its desktop TUI.
 * That does not mean every agent is read the same way: a structured channel
 * (Codex's app-server, native ACP, a hook) is always preferred over parsing
 * the agent's private record, and record parsing over reading its screen.
 * This module is the one place that ordering is written down, so callers
 * ask instead of re-deriving it per agent string.
 */
import { agentFamily } from "./records.ts";

export type AgentFamily = "claude" | "codex" | "pi" | "dsh" | "agy";

/** How fresh the phone's view of a pane is. */
export type SyncLevel = "live" | "mirror" | "terminal";

export interface AgentCapabilities {
  family: AgentFamily | null;
  /** A structured live channel: app-server events or an ACP session. */
  live: boolean;
  /** The agent writes a transcript file Baya can parse. */
  record: boolean;
  /** Approvals arrive as structured hooks instead of screen text. */
  hooks: boolean;
}

const CAPABILITIES: Record<AgentFamily, Omit<AgentCapabilities, "family">> = {
  // Claude has no live transcript channel, but its hook protocol carries
  // approvals and questions without scraping the TUI.
  claude: { live: false, record: true, hooks: true },
  // Codex's app-server is the one live channel today; the record is the
  // fallback when it is unavailable.
  codex: { live: true, record: true, hooks: false },
  pi: { live: false, record: true, hooks: false },
  dsh: { live: false, record: true, hooks: false },
  agy: { live: false, record: true, hooks: false },
};

export function capabilitiesFor(agent: string): AgentCapabilities {
  const family = agentFamily(agent);
  if (!family) return { family: null, live: false, record: false, hooks: false };
  return { family, ...CAPABILITIES[family] };
}

/** The best view available right now, not the best one the agent could offer. */
export function syncLevelFor(agent: string, liveAttached: boolean, hasRecord = true): SyncLevel {
  if (liveAttached) return "live";
  return hasRecord && capabilitiesFor(agent).record ? "mirror" : "terminal";
}
