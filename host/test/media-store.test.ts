import { existsSync, mkdtempSync, rmSync, utimesSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { saveMediaImage } from "../src/herdr/media_store.ts";
import { userMessageUpdates } from "../src/herdr/record_parsers.ts";

describe("content-addressed LRU media store", () => {
  const dirs: string[] = [];

  afterEach(() => {
    for (const dir of dirs.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  function makeHome(): string {
    const dir = mkdtempSync(join(tmpdir(), "baya-media-"));
    dirs.push(dir);
    return dir;
  }

  it("deduplicates identical image uploads by SHA-256 content hash", () => {
    const home = makeHome();
    const imgA = Buffer.from("fake-png-payload-alpha").toString("base64");
    const imgB = Buffer.from("fake-png-payload-beta").toString("base64");

    const path1 = saveMediaImage(imgA, "image/png", { bayaHome: home });
    const path2 = saveMediaImage(imgA, "image/png", { bayaHome: home });
    const path3 = saveMediaImage(imgB, "image/jpeg", { bayaHome: home });

    expect(path1).toBe(path2);
    expect(path1).toContain(join(home, "media"));
    expect(path1.endsWith(".png")).toBe(true);
    expect(path3).not.toBe(path1);
    expect(path3.endsWith(".jpg")).toBe(true);
  });

  it("evicts least-recently-used files when exceeding byte budget", () => {
    const home = makeHome();
    const a = Buffer.alloc(60, 1).toString("base64");
    const b = Buffer.alloc(60, 2).toString("base64");
    const c = Buffer.alloc(60, 3).toString("base64");

    const now = Date.now();
    const pathA = saveMediaImage(a, "image/png", { bayaHome: home, maxBytes: 130, nowMs: now });
    utimesSync(pathA, new Date(now - 30_000), new Date(now - 30_000));
    const pathB = saveMediaImage(b, "image/png", { bayaHome: home, maxBytes: 130, nowMs: now });
    utimesSync(pathB, new Date(now - 10_000), new Date(now - 10_000));
    const pathC = saveMediaImage(c, "image/png", { bayaHome: home, maxBytes: 130, nowMs: now });

    // A (oldest) must be evicted so total bytes (60 + 60 = 120 <= 130) fits.
    expect(existsSync(pathA)).toBe(false);
    expect(existsSync(pathB)).toBe(true);
    expect(existsSync(pathC)).toBe(true);
  });

  it("parses .baya/media/ paths into inline image updates and strips missing ones", () => {
    const home = makeHome();
    const bayaRoot = join(home, ".baya");
    const raw = Buffer.from("png-bytes").toString("base64");
    const saved = saveMediaImage(raw, "image/png", { bayaHome: bayaRoot });

    const updates = userMessageUpdates(`Look at this:\n${saved}`, "m1");
    expect(updates).toHaveLength(2);
    expect((updates[0]!["content"] as Record<string, unknown>)["text"]).toBe("Look at this:");
    expect((updates[1]!["content"] as Record<string, unknown>)["type"]).toBe("image");
    expect((updates[1]!["content"] as Record<string, unknown>)["data"]).toBe(raw);

    rmSync(saved, { force: true });
    const afterMissing = userMessageUpdates(`Look at this:\n${saved}`, "m2");
    expect(afterMissing).toHaveLength(1);
    expect((afterMissing[0]!["content"] as Record<string, unknown>)["text"]).toBe("Look at this:");
  });
});
