import { describe, expect, it } from "vitest";
import { withSpaces } from "../src/herdr/phone_terminals.ts";

describe("a Herdr App tab that names its space only in `where`", () => {
  it("is listed in the space of that name", () => {
    const listed = withSpaces([
      { address: "t1", labels: { "herdr.space": "baya-ws-1", where: "baya / 1" } },
      { address: "t2", labels: { where: "baya / tab 4" } },
      { address: "t3", labels: { where: "elsewhere / tab 1" } },
    ]);
    const space = (i: number) => (listed[i]!["labels"] as Record<string, string>)["herdr.space"];
    expect(space(1)).toBe("baya-ws-1");
    expect(space(2)).toBeUndefined();
  });
});
