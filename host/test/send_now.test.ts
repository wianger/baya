import { describe, expect, it } from "vitest";
import { fromClaude } from "../src/herdr/record_parsers.ts";

const said = (lines: Record<string, unknown>[]) =>
  fromClaude(lines)
    .updates.filter((u) => u["sessionUpdate"] === "user_message_chunk")
    .map((u) => (u["content"] as { text: string }).text);

const assistantTool = {
  type: "assistant",
  uuid: "a1",
  parentUuid: "u0",
  message: {
    id: "m1",
    role: "assistant",
    content: [{ type: "tool_use", id: "t1", name: "Bash", input: {} }],
  },
};

describe("a message sent as the agent was stopped", () => {
  it("is said, though written beside the stopped tool's result", () => {
    expect(
      said([
        { type: "user", uuid: "u0", parentUuid: null, message: { role: "user", content: "first" } },
        assistantTool,
        {
          type: "user",
          uuid: "u1",
          parentUuid: "a1",
          message: { role: "user", content: "send now" },
        },
        {
          type: "user",
          uuid: "r1",
          parentUuid: "a1",
          message: {
            role: "user",
            content: [{ type: "tool_result", tool_use_id: "t1", content: "rejected" }],
          },
        },
        {
          type: "user",
          uuid: "i1",
          parentUuid: "r1",
          message: {
            role: "user",
            content: [{ type: "text", text: "[Request interrupted by user for tool use]" }],
          },
        },
        {
          type: "assistant",
          uuid: "a2",
          parentUuid: "i1",
          message: { id: "m2", role: "assistant", content: [{ type: "text", text: "ok" }] },
        },
      ]),
    ).toContain("send now");
  });

  it("but one taken back and typed again is not", () => {
    expect(
      said([
        { type: "user", uuid: "u0", parentUuid: null, message: { role: "user", content: "first" } },
        assistantTool,
        { type: "user", uuid: "u1", parentUuid: "a1", message: { role: "user", content: "typo" } },
        { type: "user", uuid: "u2", parentUuid: "a1", message: { role: "user", content: "fixed" } },
        {
          type: "assistant",
          uuid: "a2",
          parentUuid: "u2",
          message: { id: "m2", role: "assistant", content: [{ type: "text", text: "ok" }] },
        },
      ]),
    ).toEqual(["first", "fixed"]);
  });
});
