/**
 * The Ed25519 public key that signs host releases (`SHA256SUMS.sig`).
 *
 * Provisioned via `HOST_SIGNING_PRIVATE_KEY` in GitHub Actions; `baya update`
 * refuses any release whose `SHA256SUMS.sig` does not verify against this key.
 */
export const UPDATE_PUBLIC_KEY_PEM = `-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAXWNA4YRzCJrm+FsHD2gfRHRUHp8WSHw2DdLxd8NNXgk=
-----END PUBLIC KEY-----`;
