import { describe, expect, it } from "vitest";
import { modelOption, parsePiModels } from "../src/herdr/models.ts";

describe("models a pane's agent switches between", () => {
  it("reads Pi's catalog", () => {
    const table = [
      "provider  model                     context  max-out  thinking  images",
      "magpie    kiro/auto                 1M       64K      yes       yes",
      "openai    gpt-5                     400K     128K     yes       yes",
      "",
    ].join("\n");
    expect(parsePiModels(table)).toEqual([
      { value: "magpie/kiro/auto", name: "kiro/auto", context: 1_000_000 },
      { value: "openai/gpt-5", name: "gpt-5", context: 400_000 },
    ]);
  });

  it("offers them as the phone's model picker", () => {
    const option = modelOption([{ value: "opus", name: "Opus" }], null);
    expect(option).toMatchObject({ id: "model", category: "model", currentValue: "opus" });
  });
});

describe("how full a pane conversation's context is", () => {
  it("reads Claude's last reply and Pi's with its model", async () => {
    const { usageOf } = await import("../src/herdr/records.ts");
    expect(
      usageOf("claude", [
        {
          type: "assistant",
          message: {
            usage: {
              input_tokens: 2,
              cache_creation_input_tokens: 1000,
              cache_read_input_tokens: 9000,
              output_tokens: 500,
            },
          },
        },
      ]),
    ).toEqual({ used: 10_502, size: 200_000, model: null });
    expect(
      usageOf("pi", [
        {
          type: "message",
          message: {
            role: "assistant",
            provider: "magpie",
            model: "kiro/auto",
            usage: { input: 3001, output: 67, cacheRead: 8576, cacheWrite: 0 },
          },
        },
      ]),
    ).toEqual({ used: 11_644, size: 0, model: "magpie/kiro/auto" });
  });

  it("knows a Pi model's window from its catalog", () => {
    const [model] = parsePiModels("provider model context\nmagpie kiro/auto 1.0M 64K yes yes\n");
    expect(model?.context).toBe(1_000_000);
  });
});

describe("settings typed into a pane's TUI", () => {
  it("types each agent's own command", async () => {
    const { optionCommand, offers } = await import("../src/herdr/models.ts");
    const effort = {
      id: "effort",
      category: "thought_level",
      options: [{ value: "high", name: "High" }],
    };
    expect(optionCommand("claude-code", effort, "high")).toBe("/effort high");
    expect(optionCommand("pi", { id: "thought_level", category: "thought_level" }, "low")).toBe(
      "/thinking low",
    );
    expect(optionCommand("pi", { id: "model", category: "model" }, "a/b")).toBe("/model a/b");
    expect(offers(effort, "high")).toBe(true);
    expect(offers(effort, "max")).toBe(false);
  });
});

describe("DeepSeek's context, from its status line", () => {
  it("reads ctx N% (used/size)", async () => {
    const { screenUsage } = await import("../src/herdr/pane_session.ts");
    expect(screenUsage("  deepseek-flash · max · carve      ctx 33% (349k/1.0m)\n")).toEqual({
      used: 349_000,
      size: 1_000_000,
    });
    expect(screenUsage("no status here")).toBeNull();
  });
});

describe("a photo for a pane agent", () => {
  it("is written where it belongs, whatever type the phone names", async () => {
    const { imageFile } = await import("../src/herdr/pane_session.ts");
    const { tmpdir } = await import("node:os");
    const { dirname, join } = await import("node:path");
    const { readFileSync, statSync } = await import("node:fs");
    const file = imageFile(Buffer.from("png!").toString("base64"), "image/../../escape");
    expect(dirname(file)).toBe(join(tmpdir(), "baya-images"));
    expect(file.endsWith(".png")).toBe(true);
    expect(readFileSync(file, "utf8")).toBe("png!");
    if (process.platform !== "win32") expect(statSync(file).mode & 0o777).toBe(0o600);
    expect(imageFile("", "image/jpeg").endsWith(".jpg")).toBe(true);
  });
});
