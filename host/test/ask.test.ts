import { describe, expect, it } from "vitest";
import { SessionHub } from "../src/acp/hub.ts";

/** A hub with one pane conversation and [phones] phones on. */
function hub(phones: number) {
  const h = new SessionHub();
  const shown: unknown[] = [];
  const session = {
    id: "herdr-w1-p1",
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
});
