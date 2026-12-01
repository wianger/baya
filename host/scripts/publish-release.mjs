#!/usr/bin/env node
/**
 * Signs a host release locally and publishes it, without putting the private
 * key in GitHub Actions.
 *
 * The workflow variable HOST_SIGNING_MODE=offline makes the release job
 * publish a draft with the binaries and SHA256SUMS. This script then:
 *
 *   1. downloads the draft's files;
 *   2. checks SHA256SUMS against every binary;
 *   3. verifies each binary's build provenance with `gh attestation verify`
 *      (so a tampered draft is not signed);
 *   4. signs SHA256SUMS with the local Ed25519 key;
 *   5. uploads SHA256SUMS.sig / SHA256SUMS.pub and publishes the release.
 *
 * Usage:
 *   node host/scripts/publish-release.mjs host-v4.67.0 --key ~/keys/host-signing.pem
 *   node host/scripts/publish-release.mjs host-v4.67.0 --key ... --no-attestation
 *   node host/scripts/publish-release.mjs host-v4.67.0 --key ... --dry-run
 */
import { execFileSync } from "node:child_process";
import { createHash, createPublicKey, sign, verify } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const args = process.argv.slice(2);
const VALUE_FLAGS = new Set(["--key", "--repo"]);
let tag;
for (let i = 0; i < args.length; i++) {
  const arg = args[i];
  if (VALUE_FLAGS.has(arg)) {
    i++;
    continue;
  }
  if (!arg.startsWith("-")) {
    tag = arg;
    break;
  }
}
if (!tag) {
  console.error(
    "Usage: node host/scripts/publish-release.mjs <host-vX.Y.Z> [--key path] [--repo owner/name] [--no-attestation] [--dry-run] [--force]",
  );
  process.exit(1);
}
const flag = (name) => args.includes(name);
const value = (name, fallback) => {
  const at = args.indexOf(name);
  return at >= 0 && args[at + 1] ? args[at + 1] : fallback;
};

const gh = process.env["GH_CLI"] ?? "gh";
const dryRun = flag("--dry-run");
const verifyAttestation = !flag("--no-attestation");
const force = flag("--force");

function run(command, argv, options = {}) {
  return execFileSync(command, argv, {
    encoding: "utf8",
    stdio: options.capture ? ["ignore", "pipe", "inherit"] : ["ignore", "inherit", "inherit"],
    ...options,
  });
}

const repo =
  value("--repo") ??
  process.env["GITHUB_REPOSITORY"] ??
  run(gh, ["repo", "view", "--json", "nameWithOwner", "-q", ".nameWithOwner"], {
    capture: true,
  }).trim();
if (!repo) {
  console.error("Could not determine the repository; pass --repo owner/name.");
  process.exit(1);
}

const keyPath = value("--key", "host-signing.pem");
let privateKeyPem = process.env["HOST_SIGNING_PRIVATE_KEY"]?.trim();
if (!privateKeyPem) {
  try {
    privateKeyPem = readFileSync(keyPath, "utf8");
  } catch {
    console.error(`No signing key: ${keyPath} is missing and HOST_SIGNING_PRIVATE_KEY is not set.`);
    process.exit(1);
  }
}
const publicKeyPem = createPublicKey(privateKeyPem)
  .export({ type: "spki", format: "pem" })
  .toString();
const fingerprint = createHash("sha256")
  .update(createPublicKey(privateKeyPem).export({ type: "spki", format: "der" }))
  .digest("hex");

const release = JSON.parse(
  run(gh, ["release", "view", tag, "--repo", repo, "--json", "isDraft,assets,tagName"], {
    capture: true,
  }),
);
if (!release.isDraft && !force) {
  console.error(`${tag} is already published. Re-run with --force to replace its signature.`);
  process.exit(1);
}
const names = release.assets.map((asset) => asset.name);
if (!names.includes("SHA256SUMS")) {
  console.error(`${tag} has no SHA256SUMS asset.`);
  process.exit(1);
}
const binaries = names.filter((name) => name.startsWith("baya-"));
if (binaries.length === 0) {
  console.error(`${tag} has no baya-* binaries.`);
  process.exit(1);
}

const dir = mkdtempSync(join(tmpdir(), "baya-release-"));
try {
  run(gh, [
    "release",
    "download",
    tag,
    "--repo",
    repo,
    "--dir",
    dir,
    "--clobber",
    ...binaries.flatMap((name) => ["--pattern", name]),
    "--pattern",
    "SHA256SUMS",
  ]);

  const sumsBytes = readFileSync(join(dir, "SHA256SUMS"));
  const sums = sumsBytes.toString("utf8");
  const verified = new Set();
  for (const line of sums.split(/\r?\n/u)) {
    const match = /^([0-9a-f]{64})\s+\*?(.+)$/u.exec(line.trim());
    if (!match) continue;
    const [, expected, name] = match;
    if (!name || name.includes("/") || name.includes("\\") || name.includes("..")) {
      console.error(`Invalid filename in SHA256SUMS: ${name}`);
      process.exit(1);
    }
    const actual = createHash("sha256")
      .update(readFileSync(join(dir, name)))
      .digest("hex");
    if (actual !== expected) {
      console.error(`${name}: checksum mismatch; refusing to sign.`);
      process.exit(1);
    }
    verified.add(name);
  }
  const missing = binaries.filter((name) => !verified.has(name));
  if (missing.length > 0) {
    console.error(`SHA256SUMS is missing entries for: ${missing.join(", ")}; refusing to sign.`);
    process.exit(1);
  }
  console.log(`Checksums match for ${binaries.length} binaries.`);

  if (verifyAttestation) {
    for (const name of binaries) {
      console.log(`Verifying build provenance: ${name}`);
      run(gh, ["attestation", "verify", join(dir, name), "--repo", repo]);
    }
  }

  const signature = sign(null, sumsBytes, privateKeyPem).toString("base64");
  if (!verify(null, sumsBytes, publicKeyPem, Buffer.from(signature, "base64"))) {
    console.error("The signature does not verify against its own public key.");
    process.exit(1);
  }
  writeFileSync(join(dir, "SHA256SUMS.sig"), `${signature}\n`);
  writeFileSync(join(dir, "SHA256SUMS.pub"), publicKeyPem);
  console.log(`Signed ${tag} with ${fingerprint.slice(0, 16)}…`);

  if (dryRun) {
    console.log("Dry run: leaving the draft unpublished.");
  } else {
    run(gh, [
      "release",
      "upload",
      tag,
      join(dir, "SHA256SUMS.sig"),
      join(dir, "SHA256SUMS.pub"),
      "--repo",
      repo,
      "--clobber",
    ]);
    run(gh, ["release", "edit", tag, "--repo", repo, "--draft=false"]);
    console.log(`Published ${tag}.`);
  }
} finally {
  rmSync(dir, { recursive: true, force: true });
}
