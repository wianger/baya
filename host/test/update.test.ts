import { createHash, generateKeyPairSync, sign } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test, vi } from "vitest";
import {
  assetName,
  cleanUpAfterUpdate,
  compareVersions,
  configuredUpdateKey,
  expectedDigest,
  installRelease,
  latestHostRelease,
  newestRelease,
  pinUpdateKey,
  verifySumsSignature,
} from "../src/update.ts";
import { UPDATE_PUBLIC_KEY_PEM } from "../src/update_key.ts";

const dirs: string[] = [];
afterEach(() => {
  vi.unstubAllGlobals();
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

describe("self update", () => {
  test("names the executable for each platform", () => {
    expect(assetName("linux", "x64")).toBe("baya-linux-x64");
    expect(assetName("win32", "x64")).toBe("baya-win32-x64.exe");
    expect(assetName("darwin", "arm64")).toBe("baya-darwin-arm64");
  });

  test("picks the newest published host release, ignoring app releases and drafts", () => {
    const asset = (name: string) => ({ name, browser_download_url: `https://x/${name}` });
    const release = newestRelease([
      { tag_name: "app-v2.6.0+98", draft: false, assets: [] },
      { tag_name: "host-v4.2.0", draft: true, assets: [] },
      { tag_name: "host-v4.1.0", draft: false, assets: [asset("SHA256SUMS")] },
      { tag_name: "host-v4.0.0", draft: false, assets: [] },
      { tag_name: "host-v4.10.0", draft: false, assets: [asset("baya-linux-x64")] },
    ]);
    expect(release?.version).toBe("4.10.0");
    expect(release?.assets.get("baya-linux-x64")).toBe("https://x/baya-linux-x64");
    expect(compareVersions("4.10.0", "4.9.9")).toBeGreaterThan(0);
  });

  test("reads the expected digest from SHA256SUMS", () => {
    const digest = "a".repeat(64);
    const sums = `${"b".repeat(64)}  baya-darwin-arm64\n${digest}  baya-linux-x64\n`;
    expect(expectedDigest(sums, "baya-linux-x64")).toBe(digest);
    expect(expectedDigest(sums, "baya-win32-x64.exe")).toBeNull();
  });

  test("embeds the production release key and allows pinning a key file", () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-upd-key-"));
    dirs.push(dir);
    expect(UPDATE_PUBLIC_KEY_PEM.trim()).toContain("BEGIN PUBLIC KEY");
    expect(configuredUpdateKey(dir)).toBe(UPDATE_PUBLIC_KEY_PEM.trim());
    const { publicKey } = generateKeyPairSync("ed25519");
    const pubPem = publicKey.export({ type: "spki", format: "pem" }).toString();
    pinUpdateKey(pubPem, dir);
    // Embedded key takes precedence when present.
    expect(configuredUpdateKey(dir)).toBe(UPDATE_PUBLIC_KEY_PEM.trim());
    expect(readFileSync(join(dir, "update-key.pem"), "utf8").trim()).toBe(pubPem.trim());
  });

  test("installRelease refuses untrusted URLs and mismatched checksums", async () => {
    const dir = mkdtempSync(join(tmpdir(), "baya-upd-"));
    dirs.push(dir);
    const exe = join(dir, "baya");
    writeFileSync(exe, "old-binary");
    const name = assetName();

    await expect(
      installRelease(
        {
          version: "9.9.9",
          assets: new Map([
            [name, `https://evil.example.com/${name}`],
            [
              "SHA256SUMS",
              "https://github.com/wianger/baya/releases/download/host-v9.9.9/SHA256SUMS",
            ],
          ]),
        },
        exe,
        { publicKeyPem: "" },
      ),
    ).rejects.toThrow(/unexpected release URL/);

    const payload = Buffer.from("new-binary");
    const goodDigest = createHash("sha256").update(payload).digest("hex");
    const base = "https://github.com/wianger/baya/releases/download/host-v9.9.9";
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url.endsWith("SHA256SUMS")
          ? new Response(`${"0".repeat(64)}  ${name}\n`, { status: 200 })
          : new Response(payload, { status: 200 }),
      ),
    );
    await expect(
      installRelease(
        {
          version: "9.9.9",
          assets: new Map([
            [name, `${base}/${name}`],
            ["SHA256SUMS", `${base}/SHA256SUMS`],
          ]),
        },
        exe,
        { publicKeyPem: "" },
      ),
    ).rejects.toThrow(/checksum/);
    expect(readFileSync(exe, "utf8")).toBe("old-binary");

    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) =>
        url.endsWith("SHA256SUMS")
          ? new Response(`${goodDigest}  ${name}\n`, { status: 200 })
          : new Response(payload, { status: 200 }),
      ),
    );
    await installRelease(
      {
        version: "9.9.9",
        assets: new Map([
          [name, `${base}/${name}`],
          ["SHA256SUMS", `${base}/SHA256SUMS`],
        ]),
      },
      exe,
      { publicKeyPem: "" },
    );
    expect(readFileSync(exe, "utf8")).toBe("new-binary");
  });

  test("latestHostRelease paginates past app-v* releases and cleans up stale .old binaries", async () => {
    const page1 = Array.from({ length: 100 }, (_, i) => ({
      tag_name: `app-v2.${i}.0+${i}`,
      draft: false,
      assets: [],
    }));
    const page2 = [
      {
        tag_name: "moonlight-deps-openssl-4.0.2-opus-1.5.2",
        draft: false,
        assets: [],
      },
      {
        tag_name: "host-v4.58.0",
        draft: false,
        assets: [
          {
            name: "SHA256SUMS",
            browser_download_url:
              "https://github.com/wianger/baya/releases/download/host-v4.58.0/SHA256SUMS",
          },
        ],
      },
    ];
    const requestedPages: string[] = [];
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        requestedPages.push(url);
        return new Response(JSON.stringify(url.includes("page=2") ? page2 : page1), {
          status: 200,
        });
      }),
    );

    const found = await latestHostRelease();
    expect(found?.version).toBe("4.58.0");
    expect(requestedPages).toHaveLength(2);

    const dir = mkdtempSync(join(tmpdir(), "baya-upd-clean-"));
    dirs.push(dir);
    const exe = join(dir, "baya.exe");
    const old = `${exe}.old`;
    writeFileSync(exe, "live");
    writeFileSync(old, "stale");
    cleanUpAfterUpdate(exe);
    expect(readFileSync(exe, "utf8")).toBe("live");
    expect(() => readFileSync(old)).toThrow();
  });

  test("verifies Ed25519 SHA256SUMS.sig and keeps live binary untouched on verification failure", async () => {
    const { publicKey, privateKey } = generateKeyPairSync("ed25519");
    const pubPem = publicKey.export({ type: "spki", format: "pem" }).toString();
    const payload = Buffer.from("signed-new-binary");
    const name = assetName();
    const digest = createHash("sha256").update(payload).digest("hex");
    const sums = Buffer.from(`${digest}  ${name}\n`, "utf8");
    const validSig = sign(null, sums, privateKey).toString("base64");

    expect(verifySumsSignature(sums, validSig, pubPem)).toBe(true);
    expect(verifySumsSignature(Buffer.from("tampered"), validSig, pubPem)).toBe(false);
    expect(verifySumsSignature(sums, "not-a-valid-sig", pubPem)).toBe(false);

    const dir = mkdtempSync(join(tmpdir(), "baya-upd-sig-"));
    dirs.push(dir);
    const exe = join(dir, "baya");
    writeFileSync(exe, "original-live");
    const base = "https://github.com/wianger/baya/releases/download/host-v9.9.9";

    // Missing required signature is rejected.
    await expect(
      installRelease(
        {
          version: "9.9.9",
          assets: new Map([
            [name, `${base}/${name}`],
            ["SHA256SUMS", `${base}/SHA256SUMS`],
          ]),
        },
        exe,
        { publicKeyPem: pubPem, requireSignature: true },
      ),
    ).rejects.toThrow(/missing SHA256SUMS\.sig/);

    // A configured key also refuses an unsigned release without being asked.
    await expect(
      installRelease(
        {
          version: "9.9.9",
          assets: new Map([
            [name, `${base}/${name}`],
            ["SHA256SUMS", `${base}/SHA256SUMS`],
          ]),
        },
        exe,
        { publicKeyPem: pubPem },
      ),
    ).rejects.toThrow(/missing SHA256SUMS\.sig/);

    // Tampered signature is rejected before touching the live binary.
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url.endsWith("SHA256SUMS.sig")) return new Response(`${"A".repeat(86)}==\n`);
        if (url.endsWith("SHA256SUMS")) return new Response(sums);
        return new Response(payload);
      }),
    );
    await expect(
      installRelease(
        {
          version: "9.9.9",
          assets: new Map([
            [name, `${base}/${name}`],
            ["SHA256SUMS", `${base}/SHA256SUMS`],
            ["SHA256SUMS.sig", `${base}/SHA256SUMS.sig`],
          ]),
        },
        exe,
        { publicKeyPem: pubPem, requireSignature: true },
      ),
    ).rejects.toThrow(/signature check failed/);
    expect(readFileSync(exe, "utf8")).toBe("original-live");

    // Valid signature passes, but failing staged verifyBinary aborts cleanly.
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string) => {
        if (url.endsWith("SHA256SUMS.sig")) return new Response(`${validSig}\n`);
        if (url.endsWith("SHA256SUMS")) return new Response(sums);
        return new Response(payload);
      }),
    );
    await expect(
      installRelease(
        {
          version: "9.9.9",
          assets: new Map([
            [name, `${base}/${name}`],
            ["SHA256SUMS", `${base}/SHA256SUMS`],
            ["SHA256SUMS.sig", `${base}/SHA256SUMS.sig`],
          ]),
        },
        exe,
        {
          publicKeyPem: pubPem,
          requireSignature: true,
          verifyBinary: () => {
            throw new Error("smoke test failed");
          },
        },
      ),
    ).rejects.toThrow(/smoke test failed/);
    expect(readFileSync(exe, "utf8")).toBe("original-live");
    expect(existsSync(`${exe}.new`)).toBe(false);

    // Valid signature + passing smoke test swaps cleanly and preserves .old backup.
    await installRelease(
      {
        version: "9.9.9",
        assets: new Map([
          [name, `${base}/${name}`],
          ["SHA256SUMS", `${base}/SHA256SUMS`],
          ["SHA256SUMS.sig", `${base}/SHA256SUMS.sig`],
        ]),
      },
      exe,
      { publicKeyPem: pubPem, requireSignature: true },
    );
    expect(readFileSync(exe, "utf8")).toBe("signed-new-binary");
    expect(readFileSync(`${exe}.old`, "utf8")).toBe("original-live");
  });
});
