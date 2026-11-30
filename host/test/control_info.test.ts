import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it, vi } from "vitest";

describe("a host leaving", () => {
  it("keeps the control file a newer host wrote", async () => {
    const home = mkdtempSync(join(tmpdir(), "baya-"));
    vi.stubEnv("BAYA_HOME", home);
    vi.resetModules();
    const { ControlServer, controlInfoPath } = await import("../src/control/server.ts");
    const server = new ControlServer({} as never, () => {});
    await server.start();
    const newer = { port: 1, token: "x", pid: process.pid + 1, started_at: Date.now() };
    writeFileSync(controlInfoPath(), JSON.stringify(newer));
    await server.close();
    expect(JSON.parse(readFileSync(controlInfoPath(), "utf8")).pid).toBe(process.pid + 1);
    vi.unstubAllEnvs();
  });
});
