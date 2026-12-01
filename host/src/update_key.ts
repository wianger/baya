/**
 * The Ed25519 public key that signs host releases (`SHA256SUMS.sig`).
 *
 * Empty until the release signing key is provisioned: `baya update` then
 * falls back to the checksum plus a first-use pin of `SHA256SUMS.pub`.
 * Paste the key printed by `node host/scripts/sign-release.mjs --public-key`
 * here and ship it in the next release; from then on a release without a
 * valid signature is refused.
 */
export const UPDATE_PUBLIC_KEY_PEM = "";
