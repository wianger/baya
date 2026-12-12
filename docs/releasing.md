# Branches, versions and releases

## Branches and commits

- `main` is the only long-lived branch. Everything released comes from it.
- Work that needs review goes on a short-lived branch, `<type>/<topic>`, and
  is merged into `main`.
- Commits follow [Conventional Commits](https://www.conventionalcommits.org):
  `<type>(<scope>): <summary>`.
  - Types: `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `build`, `ci`
    and `chore`.
  - The scope, if any, is a crate or an Android module.
  - The summary says what changed for the user, in the present tense.

## One version

Everything is released together under one version: the host's programs and
the Android app. The version is `version` in `[workspace.package]` of
`Cargo.toml`, following [Semantic Versioning](https://semver.org).

- The programs print it with `--version`.
- The APK takes it as `versionName`, with `versionCode` computed as
  `x·1000000 + y·1000 + z`.

The protocol has no version number of its own. Phone and host compare a
hash of the whole wire schema, and refuse each other when the hashes differ
(see [PROTOCOL.md](../PROTOCOL.md#hello)). Install the same release on all
devices.

## Releasing

1. Raise `version` in `Cargo.toml` (and `Cargo.lock`, with `cargo check`).
   Commit it and push to `main`.
2. Wait for CI to pass on that commit.
3. Tag and push: `git tag collie-v<x.y.z> && git push origin collie-v<x.y.z>`.

The `Release` workflow (`.github/workflows/release.yml`) then:

1. Checks the tag:
   - it is the workspace version;
   - its commit is on `main`;
   - CI passed on its commit;
   - that version is not released yet.
2. Builds, in parallel:
   - `collied`, `acp-worker`, `collie` and `collie-desktop` for x86-64
     Linux and Windows, checking that each one reports its name and the
     version;
   - the APK, signed with the release key, checking its certificate and its
     version.
3. Attests the build provenance of every file.
4. Writes `SHA256SUMS` over every file and signs it with Ed25519 into
   `SHA256SUMS.sig`. Before signing, it checks that the signing key is the
   one `collie update` trusts, and afterwards it verifies the signature.
5. Publishes the release.

| asset | |
|---|---|
| `{collied,acp-worker,collie,collie-desktop}-linux-x86_64` | the host's programs for Linux |
| `{collied,acp-worker,collie,collie-desktop}-windows-x86_64.exe` | the host's programs for Windows |
| `collie-<x.y.z>.apk` | the Android app |
| `SHA256SUMS`, `SHA256SUMS.sig` | the digests of all of them, and their signature (base64) |

A push that changes `release.yml` runs the workflow as a dry run, without
publishing. Everything is built, signed and checked, and the would-be
release is kept as the workflow's `release-dry-run` artifact.

## Keys

The workflow needs these repository secrets:

| secret | |
|---|---|
| `HOST_SIGNING_PRIVATE_KEY` | the Ed25519 key that signs `SHA256SUMS` (PEM) |
| `ANDROID_KEYSTORE` | the release keystore (`.jks`), base64 |
| `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` | its passwords and alias |

```sh
gh secret set HOST_SIGNING_PRIVATE_KEY < signing.pem
base64 -w0 release.jks | gh secret set ANDROID_KEYSTORE
```

### How `collie update` trusts a release

- The public half of the signing key is compiled into `collie`
  (`KEY` in `crates/collie-cli/src/update.rs`).
- `collie update` takes only non-draft, non-prerelease `collie-v…`
  releases of this repository.
- It refuses a release unless `SHA256SUMS.sig` verifies with that key.
- It downloads only from this repository's releases, and checks every
  program against `SHA256SUMS`. It runs each one with `--version` before
  its version directory is put in place, and switches to it only after
  that.
- There is no trust on first use and no override.

Replacing the key therefore takes a release signed with the old key whose
`collie` carries the new one. Back the private key up: it cannot be
recovered.

Anyone can check where a download was built:
`gh attestation verify <file> --repo wianger/baya`.
