import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test, vi } from "vitest";
import {
  assetName,
  cleanUpAfterUpdate,
  compareVersions,
  expectedDigest,
  installRelease,
  latestHostRelease,
  newestRelease,
} from "../src/update.ts";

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
});
