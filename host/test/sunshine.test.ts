import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:https";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, afterEach, beforeAll, describe, expect, test } from "vitest";
import { sunshineLogin, sunshinePin, sunshineState } from "../src/screen/sunshine.ts";

const dirs: string[] = [];
const servers: Server[] = [];
let certDir = "";
let sharedCert: { key: string; cert: string };

beforeAll(() => {
  certDir = mkdtempSync(join(tmpdir(), "baya-cert-"));
  const keyPath = join(certDir, "key.pem");
  const certPath = join(certDir, "cert.pem");
  execFileSync(
    "openssl",
    [
      "req",
      "-x509",
      "-newkey",
      "rsa:2048",
      "-keyout",
      keyPath,
      "-out",
      certPath,
      "-days",
      "1",
      "-nodes",
      "-subj",
      "/CN=127.0.0.1",
    ],
    { stdio: "ignore" },
  );
  sharedCert = { key: readFileSync(keyPath, "utf8"), cert: readFileSync(certPath, "utf8") };
});

afterAll(() => {
  if (certDir) rmSync(certDir, { recursive: true, force: true });
});

afterEach(async () => {
  await Promise.all(servers.splice(0).map((s) => new Promise<void>((r) => s.close(() => r()))));
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

async function startMockSunshine(
  handler: (
    method: string,
    url: string,
    auth: string | undefined,
    body: Record<string, unknown> | null,
  ) => { status: number; body?: unknown },
): Promise<number> {
  const server = createServer(sharedCert, (req, res) => {
    let raw = "";
    req.setEncoding("utf8");
    req.on("data", (c: string) => {
      raw += c;
    });
    req.on("end", () => {
      let parsed: Record<string, unknown> | null = null;
      try {
        parsed = raw ? (JSON.parse(raw) as Record<string, unknown>) : null;
      } catch {
        parsed = null;
      }
      const reply = handler(req.method ?? "GET", req.url ?? "/", req.headers.authorization, parsed);
      res.writeHead(reply.status, { "Content-Type": "application/json" });
      res.end(reply.body === undefined ? "" : JSON.stringify(reply.body));
    });
  });
  servers.push(server);
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  return (server.address() as AddressInfo).port;
}

describe("Sunshine integration", () => {
  test("reports not_windows and not_installed before probing network", async () => {
    expect(await sunshineState({ platform: "linux" })).toEqual({
      ready: false,
      reason: "not_windows",
    });
    expect(await sunshineState({ platform: "win32", executableExists: () => false })).toEqual({
      ready: false,
      reason: "not_installed",
    });
  });

  test("bootstraps a fresh Sunshine account on 307 redirect and persists credentials", async () => {
    const home = mkdtempSync(join(tmpdir(), "baya-sunshine-"));
    dirs.push(home);
    let storedAuth: string | null = null;

    const port = await startMockSunshine((method, url, auth, body) => {
      if (method === "GET" && url === "/api/pin") {
        if (!storedAuth) return { status: 307 };
        return auth === storedAuth ? { status: 200, body: { pairings: [] } } : { status: 401 };
      }
      if (method === "POST" && url === "/api/password") {
        const user = String(body?.["newUsername"] ?? "");
        const pass = String(body?.["newPassword"] ?? "");
        storedAuth = `Basic ${Buffer.from(`${user}:${pass}`).toString("base64")}`;
        return { status: 200, body: { status: true } };
      }
      return { status: 404 };
    });

    const state = await sunshineState({
      platform: "win32",
      executableExists: () => true,
      bayaHome: home,
      port,
    });
    expect(state).toEqual({
      ready: true,
      serverKind: "sunshine",
      virtualDisplaySupported: false,
    });
    const saved = JSON.parse(readFileSync(join(home, "sunshine.json"), "utf8")) as {
      username: string;
      password: string;
    };
    expect(saved.username).toBe("baya");
    expect(saved.password.length).toBeGreaterThanOrEqual(20);
  });

  test("reports foreign_account on 401 and lets sunshineLogin store valid credentials", async () => {
    const home = mkdtempSync(join(tmpdir(), "baya-sunshine-"));
    dirs.push(home);
    const expectedAuth = `Basic ${Buffer.from("admin:s3cret").toString("base64")}`;
    const port = await startMockSunshine((_m, _u, auth) =>
      auth === expectedAuth ? { status: 200, body: { pairings: [] } } : { status: 401 },
    );

    expect(
      await sunshineState({
        platform: "win32",
        executableExists: () => true,
        bayaHome: home,
        port,
      }),
    ).toEqual({ ready: false, reason: "foreign_account" });

    expect(await sunshineLogin("admin", "wrong", { bayaHome: home, port })).toBe(false);
    expect(await sunshineLogin("admin", "s3cret", { bayaHome: home, port })).toBe(true);
    expect(
      await sunshineState({
        platform: "win32",
        executableExists: () => true,
        bayaHome: home,
        port,
      }),
    ).toEqual({
      ready: true,
      serverKind: "sunshine",
      virtualDisplaySupported: false,
    });
  });

  test("sunshinePin validates PIN format, polls pending pairings, and submits newest id", async () => {
    const home = mkdtempSync(join(tmpdir(), "baya-sunshine-"));
    dirs.push(home);
    await expect(sunshinePin("12a4", "Phone", 500, { bayaHome: home })).rejects.toThrow(
      /four digits/,
    );
    await expect(sunshinePin("1234", "Phone", 500, { bayaHome: home })).rejects.toThrow(
      /no Sunshine account/,
    );

    writeFileSync(
      join(home, "sunshine.json"),
      JSON.stringify({ username: "baya", password: "pw" }),
    );
    let polls = 0;
    let submitted: Record<string, unknown> | null = null;
    const port = await startMockSunshine((method, url, _auth, body) => {
      if (method === "GET" && url === "/api/pin") {
        polls += 1;
        return {
          status: 200,
          body: {
            pairings: polls >= 2 ? [{ pairing_id: "old-id" }, { pairing_id: "new-id" }] : [],
          },
        };
      }
      if (method === "POST" && url === "/api/pin") {
        submitted = body;
        return { status: 200, body: { status: true } };
      }
      return { status: 404 };
    });

    await sunshinePin("0429", "Pixel 9", 2000, { bayaHome: home, port, pollIntervalMs: 20 });
    expect(polls).toBe(2);
    expect(submitted).toEqual({ pairing_id: "new-id", pin: "0429", name: "Pixel 9" });
  });

  test("sunshinePin times out cleanly when no pairing arrives", async () => {
    const home = mkdtempSync(join(tmpdir(), "baya-sunshine-"));
    dirs.push(home);
    writeFileSync(
      join(home, "sunshine.json"),
      JSON.stringify({ username: "baya", password: "pw" }),
    );
    const port = await startMockSunshine(() => ({ status: 200, body: { pairings: [] } }));
    await expect(
      sunshinePin("1234", "Phone", 60, { bayaHome: home, port, pollIntervalMs: 15 }),
    ).rejects.toThrow(/did not reach Sunshine/);
  });
});
