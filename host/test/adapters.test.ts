import { describe, expect, test } from "vitest";
import { capabilitiesFor, syncLevelFor } from "../src/herdr/adapters.ts";

describe("agent adapters", () => {
  test("prefers a live channel, then the record, then the screen", () => {
    expect(syncLevelFor("codex", true)).toBe("live");
    expect(syncLevelFor("codex", false)).toBe("mirror");
    expect(syncLevelFor("claude", false)).toBe("mirror");
    expect(syncLevelFor("something-else", false)).toBe("terminal");
  });

  test("knows which agents carry live sync and structured hooks", () => {
    expect(capabilitiesFor("claude-code")).toMatchObject({
      family: "claude",
      hooks: true,
      live: true,
      record: true,
    });
    expect(capabilitiesFor("agy")).toMatchObject({ family: "agy", live: true, hooks: true });
    expect(capabilitiesFor("dsh")).toMatchObject({ family: "dsh", live: true, hooks: true });
    expect(capabilitiesFor("pi")).toMatchObject({ family: "pi", live: true, hooks: true });
    expect(capabilitiesFor("unknown").family).toBeNull();
  });
});
