import { execFileSync } from "node:child_process";
import { createHash, createPublicKey, generateKeyPairSync, verify } from "node:crypto";
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, test } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const script = resolve(here, "../scripts/publish-release.mjs");
const dirs: string[] = [];

afterEach(() => {
  for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

/** A stand-in for `gh` that serves one draft and records the publish. */
function fakeGh(dir: string): string {
  const path = join(dir, "gh");
  writeFileSync(
    path,
    `#!/bin/sh
cmd="$1"; shift
if [ "$cmd" = "release" ]; then
  sub="$1"; shift
  if [ "$sub" = "view" ]; then
    printf '%s\\n' '{"isDraft":true,"tagName":"host-v9.9.9","assets":[{"name":"SHA256SUMS"},{"name":"baya-linux-x64"}]}'
  elif [ "$sub" = "download" ]; then
    target=""
    while [ $# -gt 0 ]; do
      case "$1" in --dir) target="$2"; shift 2;; *) shift;; esac
    done
    cp "$FAKE_RELEASE_DIR/SHA256SUMS" "$FAKE_RELEASE_DIR/baya-linux-x64" "$target"/
  elif [ "$sub" = "upload" ]; then
    cp "$2" "$3" "$FAKE_RELEASE_DIR"/
    : > "$FAKE_RELEASE_DIR/uploaded"
  elif [ "$sub" = "edit" ]; then
    : > "$FAKE_RELEASE_DIR/published"
  fi
elif [ "$cmd" = "attestation" ]; then
  exit 0
fi
`,
    { mode: 0o755 },
  );
  chmodSync(path, 0o755);
  return path;
}

function fixture(): { dir: string; key: string; sums: string } {
  const dir = mkdtempSync(join(tmpdir(), "baya-publish-"));
  dirs.push(dir);
  const binary = Buffer.from("release binary");
  writeFileSync(join(dir, "baya-linux-x64"), binary);
  const digest = createHash("sha256").update(binary).digest("hex");
  const sums = `${digest}  baya-linux-x64\n`;
  writeFileSync(join(dir, "SHA256SUMS"), sums);
  const { privateKey } = generateKeyPairSync("ed25519");
  const key = privateKey.export({ type: "pkcs8", format: "pem" }).toString();
  writeFileSync(join(dir, "host-signing.pem"), key, { mode: 0o600 });
  return { dir, key, sums };
}

function run(dir: string): void {
  execFileSync(
    process.execPath,
    [
      script,
      "host-v9.9.9",
      "--repo",
      "test/repo",
      "--key",
      join(dir, "host-signing.pem"),
      "--no-attestation",
    ],
    {
      env: { ...process.env, GH_CLI: fakeGh(dir), FAKE_RELEASE_DIR: dir },
      stdio: "pipe",
    },
  );
}

describe("offline release signing", () => {
  test("signs the draft manifest, uploads it, and publishes", () => {
    const { dir, key, sums } = fixture();
    run(dir);

    const signature = readFileSync(join(dir, "SHA256SUMS.sig"), "utf8");
    // Verify against the key the script actually used.
    const pub = createPublicKey(key).export({ type: "spki", format: "pem" }).toString();
    expect(verify(null, Buffer.from(sums), pub, Buffer.from(signature, "base64"))).toBe(true);
    expect(existsSync(join(dir, "uploaded"))).toBe(true);
    expect(existsSync(join(dir, "published"))).toBe(true);
  });

  test("refuses to sign a draft whose checksum does not match", () => {
    const { dir } = fixture();
    writeFileSync(join(dir, "baya-linux-x64"), "tampered");
    expect(() => run(dir)).toThrow();
    expect(existsSync(join(dir, "published"))).toBe(false);
  });
});
