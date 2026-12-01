#!/usr/bin/env node
/**
 * Generates the Ed25519 keypair that signs host releases.
 *
 * Writes the private key to `host-signing.pem` (0600, never commit it) and
 * prints the public key to embed in `host/src/update_key.ts`. The private key
 * is the only copy: back it up in a password manager or an offline secret.
 *
 * Usage:
 *   node host/scripts/new-signing-key.mjs [path]
 *   HOST_SIGNING_PRIVATE_KEY="$(cat host-signing.pem)" node host/scripts/sign-release.mjs --public-key
 */
import { generateKeyPairSync } from "node:crypto";
import { existsSync, writeFileSync } from "node:fs";

const target = process.argv[2] ?? "host-signing.pem";
if (existsSync(target)) {
  console.error(`${target} exists; refusing to overwrite the signing key.`);
  process.exit(1);
}

const { privateKey, publicKey } = generateKeyPairSync("ed25519");
const privatePem = privateKey.export({ type: "pkcs8", format: "pem" }).toString();
const publicPem = publicKey.export({ type: "spki", format: "pem" }).toString();
writeFileSync(target, privatePem, { mode: 0o600 });

process.stdout.write(publicPem);
console.error(
  [
    "",
    `Wrote ${target} (mode 0600).`,
    "Keep it out of the repository and back it up: it is the only copy.",
    "Add it to GitHub as the repository secret HOST_SIGNING_PRIVATE_KEY:",
    `  gh secret set HOST_SIGNING_PRIVATE_KEY < ${target}`,
    "",
    "Paste the public key above into host/src/update_key.ts:",
    `  export const UPDATE_PUBLIC_KEY_PEM = \`${publicPem.trim()}\`;`,
    "",
  ].join("\n"),
);
