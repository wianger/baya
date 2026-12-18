# Development

Collie is one Rust workspace (`crates/`, `xtask/`) and one Android Gradle
build (`apps/android/`), which reaches the Rust core through UniFFI. The
design, and a record of each phase, is
[design.md](design.md). The wire is in
[PROTOCOL.md](../PROTOCOL.md).

## Layout

The crates are in layers, and `cargo xtask check-layers` enforces them in CI:

| layer | crates | may use |
|---|---|---|
| L0 model | `core-schema`, `core-reducer` | serde, postcard; no I/O, clock or randomness |
| L1 ports | `core-ports` | L0; the traits every adapter implements |
| L2 adapters | `store-sqlite`, `net-tailscale`, `term-herdr`, `term-vt`, `term-render`, `screen-sunshine`, `ipc-local`, `vcs` | L0, L1, their own libraries; not each other |
| L3 programs | `collied`, `acp-worker`, `collie-cli`, `desktop-tui`, `mobile-ffi` | L0–L2; not each other |

The layer rules also pin some libraries to one crate each:

- `agent-client-protocol` is used only in `acp-worker`;
- `libghostty-vt` only in `term-vt`, built from `vendor/libghostty-vt-sys`
  with Zig.

`testkit` holds the in-memory implementations of the ports, a fake agent
(ACP v1 and v2) and the end-to-end tests. It is a dev-dependency only.

On Android, the module graph is checked when Gradle configures:

- `:ffi` (the generated bindings) → `:core` → `:feature-*` → `:app`, with
  `:ui` for every feature;
- Moonlight's core sits in `:moonlight-bridge`, which only `:feature-screen`
  may use.

## Tools

- **Rust**: the toolchain in `rust-toolchain.toml`, which rustup installs by
  itself.
- **Zig**: the version in `.zig-version`, on `PATH`, for libghostty-vt. On
  Windows, build with the MSVC of Visual Studio 2022 (14.4x). Newer MSVC
  STLs reject the Clang that this Zig bundles.
- **For the tests**:
  - [herdr-core](https://github.com/herdrdev/herdr-core)'s `hc`, given as
    `COLLIE_HC`;
  - [jj](https://github.com/jj-vcs/jj) on `PATH`.

  CI pins both versions and their SHA-256 (`.github/workflows/ci.yml`).
- **A Vulkan device** for `term-render`'s GPU test. On a headless Linux
  machine, Mesa's lavapipe (`mesa-vulkan-drivers`) is enough. With
  `COLLIE_REQUIRE_GPU=1`, as in CI, the test fails if there is no device
  instead of skipping.
- **For Android**:
  - JDK 21 or newer (Robolectric draws with Android 36, which needs it; the app still targets Java 17);
  - the Android SDK with the NDK in `.ndk-version`, CMake 4.1.2 and
    platform `android-37.2`;
  - `cargo-ndk`;
  - the Rust targets `aarch64-linux-android` and `x86_64-linux-android`.

## Rust

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo xtask e2e            # real collied, workers and agents, killed and restarted
cargo xtask check-layers
cargo deny --locked check  # licences, advisories, duplicate versions
```

`cargo xtask e2e` builds the programs, then runs the ignored tests that start
them as real processes. Name tests to run only those
(`cargo xtask e2e sessions approvals`).

`cargo xtask e2e --agent` runs one session against a real agent:

```sh
COLLIE_AGENT="claude-agent-acp" cargo xtask e2e --agent
```

- `COLLIE_AGENT_MODE`: the mode in which the agent asks before acting, if
  it is not `default`.
- `COLLIE_AGENT_ASKS=no`: for an agent that never asks.

### Wire changes

Changing any wire type changes `WIRE_HASH`; changing a stored event or its key also changes `EVENTS_HASH`, which empties the host session logs (`collie reset-store`) and the phone mirror. Either way the `contracts` tests fail.
Regenerate the golden vectors with `cargo xtask gen-contracts` and commit
them with the change (`contracts/README.md`).

### Running a host from source

```sh
cargo build -p collied -p acp-worker -p collie-cli -p desktop-tui
target/debug/collied --root /tmp/collie-dev
```

collied finds `acp-worker` beside itself. Its first start
joins the Tailnet once to learn who the host is, so the data directory needs a `collie.toml`
with `[tailnet]`: `collie init --root /tmp/collie-dev` writes one (it refuses
a directory that has one already; `collie doctor` checks it), with Tailscale
running and this computer signed in. Once the host's identity is kept, collied
also starts offline, or with `[tailnet]` removed, and serves this computer's
desk and sessions, saying it is off the network. `target/debug/collie --root
/tmp/collie-dev` shows them (it runs the `collie-desktop` beside it).

## Android

The Rust library and its Kotlin bindings are generated first. Gradle never
runs cargo:

```sh
cargo xtask android-build             # debug; --release for a release library
cd apps/android
./gradlew assembleDebug ktlintCheck test
```

A release build needs the release key, which it reads from the environment:

- `COLLIE_KEYSTORE`, the `.jks` file;
- `COLLIE_KEYSTORE_PASSWORD`;
- `COLLIE_KEY_ALIAS`;
- `COLLIE_KEY_PASSWORD`.

Without them `assembleRelease` fails rather than produce an APK signed with
something else. The release key's certificate:

```text
SHA-256 bdaba7b38a226cf6bcf2673d24a8f56453ffdce66f3b3402e48e0bca7b884eaa
```

The APK's version is the workspace's: `versionName` is `version` in
`Cargo.toml`, and `versionCode` is `x·1000000 + y·1000 + z`.

Moonlight's C core lives in `apps/android/moonlight-bridge/src/main/cpp`,
copied from upstream file for file (`moonlight-common-c/UPSTREAM.md`).
TF-PSA-Crypto and Opus are built from source tarballs, which CMake
downloads and checks against their SHA-256.

The app's own icon is `ic_collie` in `:core`.
