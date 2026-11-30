import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { encodeFrame, FrameReader, HerdrCore } from "../src/herdr/core.ts";
import { PhoneTerminals } from "../src/herdr/phone_terminals.ts";

const fake = fileURLToPath(new URL("./fixtures/fake-hc.mjs", import.meta.url));

class Phone {
  readonly notes: Array<{ method: string; params: Record<string, unknown> }> = [];
  readonly bytes: Array<{ stream: number; offset: number; text: string }> = [];
  notify(method: string, params: Record<string, unknown>) {
    this.notes.push({ method, params });
  }
  async sendData(stream: number, offset: number, bytes: Buffer) {
    this.bytes.push({ stream, offset, text: bytes.toString() });
  }
}

async function until(check: () => boolean): Promise<void> {
  const end = Date.now() + 5000;
  while (!check()) {
    if (Date.now() > end) throw new Error("timed out");
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
}

describe("herdr-core", () => {
  let core: HerdrCore | undefined;
  afterEach(() => core?.dispose());

  it("reads frames split anywhere", () => {
    const reader = new FrameReader();
    const whole = Buffer.concat([
      encodeFrame(0, 0, Buffer.from("{}")),
      encodeFrame(7, 3, Buffer.from([80, 0, 24, 0])),
    ]);
    expect(reader.push(whole.subarray(0, 5))).toEqual([]);
    const frames = reader.push(whole.subarray(5));
    expect(frames.map((f) => [f.channel, f.kind, f.payload.length])).toEqual([
      [0, 0, 2],
      [7, 3, 4],
    ]);
  });

  it("streams a terminal to the phone, with keys, sizes and credit back", async () => {
    core = new HerdrCore(async () => [process.execPath, fake]);
    const hc = core;
    const phone = new Phone();
    const terminals = new PhoneTerminals(phone, hc);

    const attached = await terminals.attach({ terminal: "t1", stream: 9, cols: 50, rows: 20 });
    expect(attached["terminal"]).toMatchObject({ address: "t1" });
    await until(() => phone.bytes.length === 1);
    expect(phone.bytes[0]).toEqual({ stream: 9, offset: 0, text: "paint 50x20 history=100000" });

    terminals.input(9, "ls\r");
    terminals.resize(9, 61, 17);
    await until(() => phone.bytes.length === 3);
    expect(phone.bytes.slice(1)).toEqual([
      { stream: 9, offset: 26, text: "echo:ls\r" },
      { stream: 9, offset: 34, text: "size:61x17" },
    ]);
    // Every byte the phone took went back to hc as credit.
    const { credit } = await hc.call("terminal.get", { terminal: "t1" });
    expect(credit).toBe(44);

    // Its program ends on the computer: the phone hears why.
    await hc.call("terminal.kill", { terminal: "t1" });
    await until(() => phone.notes.some((n) => n.method === "_baya/terminal_closed"));
    expect(phone.notes.find((n) => n.method === "_baya/terminal_closed")!.params).toEqual({
      stream: 9,
      reason: "killed",
      exit_code: 0,
    });
    terminals.close();
  });

  it("a shell opened in a space takes its agent's size there", async () => {
    core = new HerdrCore(async () => [process.execPath, fake]);
    const hc = core;
    const terminals = new PhoneTerminals(new Phone(), hc);
    const run = (await terminals.run({ space: "s1" })) as { params: Record<string, unknown> };
    expect(run.params["size"]).toEqual({ cols: 120, rows: 40 });
    // Sized by the phone when it says so.
    const own = (await terminals.run({ space: "s1", cols: 50, rows: 20 })) as {
      params: Record<string, unknown>;
    };
    expect(own.params["size"]).toEqual({ cols: 50, rows: 20 });
    terminals.close();
  });

  it("a shell the phone made is watched at the size it was made at", async () => {
    core = new HerdrCore(async () => [process.execPath, fake]);
    const phone = new Phone();
    const terminals = new PhoneTerminals(phone, core);
    await terminals.attach({ terminal: "t9", stream: 4, observe: true });
    await until(() => phone.bytes.length === 1);
    // Viewed (so hc keeps its size), not watched only, and the phone told
    // that size before the first paint.
    expect(phone.bytes[0]).toMatchObject({ stream: 4, text: "paint 100x30 history=100000" });
    expect(phone.notes.find((n) => n.method === "_baya/terminal_size")?.params).toEqual({
      stream: 4,
      cols: 100,
      rows: 30,
    });
    terminals.close();
  });

  it("closing a terminal ends its program and removes it", async () => {
    core = new HerdrCore(async () => [process.execPath, fake]);
    const hc = core;
    const terminals = new PhoneTerminals(new Phone(), hc);
    await terminals.end("t1");
    const calls = await hc.call("calls", {});
    expect(calls["methods"]).toEqual(expect.arrayContaining(["terminal.kill", "terminal.rm"]));
    terminals.close();
  });

  it("errors carry hc's hint, and a lost core comes back on the next call", async () => {
    core = new HerdrCore(async () => [process.execPath, fake]);
    const hc = core;
    await expect(hc.call("terminal.nope", {})).rejects.toThrow("no terminal.nope — try t1");
    hc.dispose();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(await hc.call("terminal.list", {})).toMatchObject({
      terminals: [{ address: "t1" }, { address: "t8" }],
    });
  });

  it("reads a terminal's history as text, at most one hundred thousand lines", async () => {
    core = new HerdrCore(async () => [process.execPath, fake]);
    const terminals = new PhoneTerminals(new Phone(), core);
    expect(await terminals.read("t1", 500)).toMatchObject({ text: "read t1 lines=500" });
    expect(await terminals.read("t1", 200_000)).toMatchObject({ text: "read t1 lines=100000" });
    terminals.close();
  });

  it("says when hc is not installed", async () => {
    const hc = new HerdrCore(async () => null);
    core = hc;
    const terminals = new PhoneTerminals(new Phone(), hc);
    expect(await terminals.list()).toEqual({ available: false, terminals: [] });
    await expect(hc.call("terminal.list", {})).rejects.toMatchObject({ kind: "not_installed" });
  });
});
