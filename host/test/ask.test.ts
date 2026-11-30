import { describe, expect, it } from "vitest";
import { SessionHub } from "../src/acp/hub.ts";

/** A hub with one pane conversation and [phones] phones on. */
function hub(phones: number) {
  const h = new SessionHub();
  const shown: unknown[] = [];
  const session = {
    id: "herdr-w1-p1",
    agent: "claude",
    cwd: "/home/dev/repo",
    recordFile: "/tmp/conv-1.jsonl",
    agentSessionId: "conv-1",
    setQuestion: (q: unknown) => shown.push(q),
  };
  (h as unknown as { panes: Map<string, unknown> }).panes.set(session.id, session);
  Object.defineProperty(h, "connectedPhones", { get: () => phones });
  return { h, shown };
}

describe("an agent's question, asked on the phone", () => {
  it("waits for the phone's answer, shown meanwhile", async () => {
    const { h, shown } = hub(1);
    const asked = h.ask({
      session_id: "conv-1",
      event: "PermissionRequest",
      tool_name: "Bash",
      tool_input: { command: "ls" },
      permission_suggestions: [{ type: "addRules" }],
    });
    const question = shown[0] as { id: string; always: boolean; tool: string };
    expect(question).toMatchObject({ tool: "Bash", always: true });
    h.answer(question.id, { decision: "allow" });
    expect(await asked).toEqual({ decision: "allow" });
    expect(shown.at(-1)).toBeNull();
    expect(() => h.answer(question.id, {})).toThrow("already answered");
  });

  it("is withdrawn when its hook goes away", async () => {
    const { h, shown } = hub(1);
    const gone = new AbortController();
    const asked = h.ask({ session_id: "conv-1", event: "PreToolUse" }, gone.signal);
    gone.abort();
    expect(await asked).toBeNull();
    expect(shown.at(-1)).toBeNull();
  });

  it("isn't asked with no phone here, or for a conversation not here", async () => {
    expect(await hub(0).h.ask({ session_id: "conv-1" })).toBeNull();
    expect(await hub(1).h.ask({ session_id: "elsewhere" })).toBeNull();
  });

  it("falls back to cwd/transcript matching and tracks queue pendingCount + alwaysSummary", async () => {
    const { h, shown } = hub(1);
    const first = h.ask({
      session_id: "brand-new-id",
      cwd: "/home/dev/repo/",
      event: "PermissionRequest",
      tool_name: "Bash",
      tool_input: { command: "git status" },
      permission_suggestions: [
        { type: "addRules", rules: [{ toolName: "Bash", ruleContent: "git:*" }] },
      ],
    });
    const second = h.ask({
      session_id: "conv-1",
      event: "PermissionRequest",
      tool_name: "Edit",
      tool_input: { file_path: "a.ts" },
    });
    const q1 = shown[0] as {
      id: string;
      alwaysSummary?: string;
      pendingCount?: number;
      expiresAt?: number;
    };
    expect(q1.alwaysSummary).toBe("Bash(git:*)");
    expect(q1.pendingCount).toBe(1);
    expect(typeof q1.expiresAt).toBe("number");
    // Second queued ask updates pendingCount to 2 on the head question.
    const q1Updated = shown[1] as { id: string; pendingCount?: number };
    expect(q1Updated.id).toBe(q1.id);
    expect(q1Updated.pendingCount).toBe(2);

    h.answer(q1.id, { decision: "allow" });
    expect(await first).toEqual({ decision: "allow" });
    const q2 = shown[2] as { id: string; tool: string; pendingCount?: number };
    expect(q2.tool).toBe("Edit");
    expect(q2.pendingCount).toBe(1);
    h.answer(q2.id, { decision: "deny" });
    expect(await second).toEqual({ decision: "deny" });
    expect(shown.at(-1)).toBeNull();
  });
});
