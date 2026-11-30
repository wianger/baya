import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  encapsulateMlKem768,
  generateKeyPair,
  generateMlKem768KeyPair,
  Initiator,
  MessageReader,
  Responder,
  sealMessage,
} from "../src/transport/noise.ts";
import { discoverCandidateEndpoints, saveTunnelUrl } from "../src/transport/tunnel.ts";
import {
  clearPendingUpdate,
  readPendingUpdate,
  rollbackRelease,
  verifyRunningHealth,
  writePendingUpdate,
} from "../src/update.ts";
import { gitCommitDiff, gitStage, gitStatus, gitUnstage } from "../src/workspace/git.ts";
import {
  grepSessionFiles,
  searchSessionFiles,
  writeSessionFile,
} from "../src/workspace/session_files.ts";

const temps: string[] = [];
function tempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  temps.push(dir);
  return dir;
}

afterEach(() => {
  while (temps.length) {
    const dir = temps.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("workspace search, grep, and inline file write", () => {
  it("searches files, greps content, and writes atomically inside root", async () => {
    const root = tempDir("baya-files-");
    mkdirSync(join(root, "src"), { recursive: true });
    const file = join(root, "src", "hello.ts");
    writeFileSync(file, "export const greeting = 'hello world';\n", "utf8");

    const found = await searchSessionFiles(root, "hello");
    expect(found.files.some((f) => f.relativePath === "src/hello.ts")).toBe(true);

    const grepped = await grepSessionFiles(root, "greeting");
    expect(grepped.matches.length).toBeGreaterThanOrEqual(1);
    expect(grepped.matches[0]?.relativePath).toBe("src/hello.ts");
    expect(grepped.matches[0]?.line).toBe(1);

    const saved = await writeSessionFile(root, file, "export const greeting = 'updated';\n");
    expect(saved.content).toBe("export const greeting = 'updated';\n");
    expect(readFileSync(file, "utf8")).toBe("export const greeting = 'updated';\n");

    await expect(writeSessionFile(root, join(root, "..", "escape.txt"), "nope")).rejects.toThrow();
  });
});

describe("git stage, unstage, and commit diff", () => {
  it("stages/unstages individual files and returns full commit diff", async () => {
    const repo = tempDir("baya-git-p2-");
    const run = (...args: string[]) =>
      execFileSync("git", args, { cwd: repo, encoding: "utf8", stdio: "pipe" });
    run("init");
    run("config", "user.email", "test@example.com");
    run("config", "user.name", "Test");
    writeFileSync(join(repo, "a.txt"), "line1\n");
    run("add", "a.txt");
    run("commit", "-m", "initial commit");
    writeFileSync(join(repo, "a.txt"), "line1\nline2\n");

    const staged = (await gitStage(repo, ["a.txt"])) as {
      files: Array<{ path: string; staged: boolean }>;
    };
    expect(staged.files.find((f) => f.path === "a.txt")?.staged).toBe(true);

    const unstaged = (await gitUnstage(repo, ["a.txt"])) as {
      files: Array<{ path: string; staged: boolean }>;
    };
    expect(unstaged.files.find((f) => f.path === "a.txt")?.staged).toBe(false);

    const status = (await gitStatus(repo)) as { files: Array<{ path: string; staged: boolean }> };
    expect(status.files.find((f) => f.path === "a.txt")?.staged).toBe(false);

    const head = run("rev-parse", "--short", "HEAD").trim();
    const diff = await gitCommitDiff(repo, head);
    expect(diff.subject).toBe("initial commit");
    expect(diff.diff).toContain("+line1");
  });
});

describe("Noise_IKpq hybrid X25519 + ML-KEM-768 handshake", () => {
  it("negotiates matching post-quantum hybrid transport keys", () => {
    const prologue = Buffer.from("baya/1", "ascii");
    const serverStatic = generateKeyPair();
    const clientStatic = generateKeyPair();
    const pq = generateMlKem768KeyPair();

    const initiator = new Initiator({
      prologue,
      staticKey: clientStatic,
      remoteStatic: serverStatic.publicKey,
    });
    const msg1 = initiator.writeMessage(
      Buffer.from(JSON.stringify({ pqEk: pq.encapsulationKey.toString("base64") })),
    );

    const responder = new Responder({ prologue, staticKey: serverStatic });
    const read1 = responder.readMessage(msg1);
    const parsed1 = JSON.parse(read1.payload.toString("utf8")) as { pqEk: string };
    const encap = encapsulateMlKem768(Buffer.from(parsed1.pqEk, "base64"));

    const { message: msg2, session: serverSession } = responder.writeMessage(
      Buffer.from(
        JSON.stringify({ pqSuite: "ml-kem-768", pqCt: encap.ciphertext.toString("base64") }),
      ),
      encap.sharedKey,
    );
    expect(serverSession.postQuantum).toBe(true);

    const { session: clientSession } = initiator.readMessage(msg2, (reply) => {
      const parsed2 = JSON.parse(reply.toString("utf8")) as { pqCt: string };
      return pq.decapsulate(Buffer.from(parsed2.pqCt, "base64"));
    });
    expect(clientSession.postQuantum).toBe(true);

    const frames = sealMessage(clientSession.send, Buffer.from("post-quantum hello"));
    const reader = new MessageReader();
    const received = reader.read(serverSession.receive, frames[0]!);
    expect(Buffer.isBuffer(received) ? received.toString("utf8") : "").toBe("post-quantum hello");
  });
});

describe("host self-update rollback and multi-path endpoint discovery", () => {
  it("rolls back .old backup when health verification fails", async () => {
    const dir = tempDir("baya-update-rb-");
    const exe = join(dir, "baya");
    const old = `${exe}.old`;
    writeFileSync(exe, "broken-v2");
    writeFileSync(old, "good-v1");

    writePendingUpdate(
      {
        fromVersion: "4.61.0",
        toVersion: "4.62.0",
        executable: exe,
        backup: old,
        startedAt: new Date().toISOString(),
      },
      dir,
    );
    expect(readPendingUpdate(dir)?.toVersion).toBe("4.62.0");

    const healthy = await verifyRunningHealth(async () => false, {
      timeoutMs: 60,
      intervalMs: 20,
    });
    expect(healthy).toBe(false);

    expect(rollbackRelease(exe, dir)).toBe(true);
    expect(readFileSync(exe, "utf8")).toBe("good-v1");
    expect(existsSync(old)).toBe(false);
    expect(readPendingUpdate(dir)).toBeNull();
    clearPendingUpdate(dir);
  });

  it("advertises Tailnet, LAN, and VPN-free tunnel endpoints without duplicates", () => {
    const dir = tempDir("baya-tunnel-");
    saveTunnelUrl("https://demo-baya.trycloudflare.com", dir);
    const urls = discoverCandidateEndpoints({
      tailnetEndpoint: "https://pc.tail.ts.net/baya-pair/wsl/direct",
      localPort: 7480,
      label: "wsl",
      bayaHome: dir,
    });
    expect(urls[0]).toBe("https://pc.tail.ts.net/baya-pair/wsl/direct");
    expect(urls).toContain("https://demo-baya.trycloudflare.com/baya-pair/wsl/direct");
    saveTunnelUrl(null, dir);
  });
});
