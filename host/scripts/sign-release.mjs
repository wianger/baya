#!/usr/bin/env node
/**
 * Signs a release manifest (e.g. SHA256SUMS) with an Ed25519 private key PEM,
 * writing a detached base64 signature to `<file>.sig`.
 *
 * Usage:
 *   HOST_SIGNING_PRIVATE_KEY="<pem>" node host/scripts/sign-release.mjs bin/SHA256SUMS
 */
import { createPublicKey, sign } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";

const file = process.argv[2];
const privateKeyPem = process.env["HOST_SIGNING_PRIVATE_KEY"]?.trim();
if (!file) {
  console.error("Usage: node host/scripts/sign-release.mjs <file>");
  console.error("       node host/scripts/sign-release.mjs --public-key");
  process.exit(1);
}
if (!privateKeyPem) {
  console.error("HOST_SIGNING_PRIVATE_KEY is not set; skipping signature.");
  process.exit(0);
}

if (file === "--public-key") {
  process.stdout.write(createPublicKey(privateKeyPem).export({ type: "spki", format: "pem" }));
  process.exit(0);
}

const data = readFileSync(file);
const signature = sign(null, data, privateKeyPem).toString("base64");
writeFileSync(`${file}.sig`, `${signature}\n`, "utf8");
console.log(`Signed ${file} -> ${file}.sig`);
