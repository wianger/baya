# Deep polish

The second pass over Collie, after the first version: nothing is aimed at
"quickly usable", only at getting every detail right, with zero
compatibility with older versions and the layers kept apart. Anything may be
reconsidered, from the language and tools to the UI, the features and the
architecture. **Every item is researched and discussed before it is
changed**: Claude and Gemini (Antigravity, in a neighbouring herdr pane)
audit independently, check each other's claims against the code, and agree
on the change. Decisions that reverse something the user settled in
`design.md` go back to the user before any code changes.

The audits behind this list: Gemini's round-0 audit (about 120 findings),
and Claude's own (8 findings). Claims are checked before they are acted on:
some of the round-0 claims were wrong, for example that host databases are
created world-readable (they are `0o600`).

Status: ☐ open · ◐ in progress · ☑ done · ✗ rejected (with the reason).

## Phase A — correctness (verified, unambiguous)

| | Item | Where | Check |
|---|---|---|---|
| ☑ | A transient `accept()` error ended the accept loop for good: the host went silently deaf. Now it waits (50 ms doubling to 1 s) and goes on; collied's loop ends only on `Closed`, which now means shutdown. No test: provoking accept errors means exhausting descriptors in the test process | `net-tailscale/src/node.rs:241`, `collied/src/network.rs:135` | confirmed |
| ☑ | The worker spun at 100% CPU once the agent link task was gone (a panic). Now it stops as a crashed worker does, with why (`Stopped::LinkFailed`, the panic message), so the session can be resumed with a new link | `acp-worker/src/runtime.rs:161` | confirmed |
| ☑ | The desktop's rotation recreated `MainActivity` (no `configChanges`), so it could capture "landscape" as the orientation to return to and trap the app. `configChanges` for orientation, size, layout and keyboard (not `uiMode`/`density`, per Gemini) | `AndroidManifest.xml`, `DesktopScreen.kt:79-94` | confirmed |
| ☑ | Diff parser: a removed `-- …` or added `++ …` line inside a hunk started a new file. It now counts each hunk's lines from its `@@` header (a missing count is one; `\ No newline` counts for neither side; an empty line is trimmed context); tested | `desktop-tui/src/diff.rs:60-79` | confirmed |
| ☑ | A panic left the outer terminal in Kitty keyboard and bracketed-paste mode. A guard and a panic hook ahead of ratatui's turn both off, once only. No test: it needs a deliberate panic in the program | `desktop-tui/src/main.rs:69-84` | confirmed |
| ☑ | The phone could drop a host's first frames (Welcome, Path, Agents, Sessions…): the link's readers ran before the engine knew the host. Seen as an e2e timeout on Linux CI; root cause found by Gemini. Readers now wait for the engine to keep the link; two tests fail without it | `mobile-ffi/src/engine/link.rs` | fixed |
| ☑ | Host databases and blobs were created with the default umask (0o644), not owner-only like the phone's (Claude wrongly refuted this; Gemini showed `create_private` is only used for `mirror.db`) | `store-sqlite/src/{index,events,blobs,layout}.rs` | fixed: the data directory is made 0700, every directory made in it 0700, every database, blob and the host file 0600; tested |
| ☑ | collied that could not bind its port at start (it was briefly taken) stayed off the network for good while reporting itself running: seen on the real Windows host after a test. It now tries again after 1 s, doubling to 60 s, and says so each time; a node that is not this data's host still stays off. An e2e test holds the port, then lets go; it fails without the fix | `collied/src/network.rs` | fixed |
| ☑ | An abort with prompts queued behind a running turn wrote `TurnEnded` for a turn that never started, before the running one ended: the reducer showed the session idle while it ran, then ignored its real end. Queued prompts are now marked `PromptDropped` (an explicit event in the prompt's place, not Gemini's `TurnId(0)` sentinel); tested, across a restart too | `acp-worker/src/core.rs` | fixed |
| ☑ | "Remove" did nothing on a host learned from another host's word. It is now "Forget", which drops the host, its addresses, sessions, mirror and approvals. The Tailnet stays the truth: a host still on it comes back with the next host's word, so it is offered on unlinked hosts and on the last linked one only (Gemini: without the latter, a phone could never leave a live host). Engine tests | `mobile-ffi/src/engine`, `HostsScreen.kt` | fixed |
| ☑ | A choice tapped on a lock-screen approval was posted over by the undecided notice at the next approvals update. `Posted` keeps tapped ones apart until they stop waiting; unit test fails without it | `core/notify/LiveApprovals.kt`, `Posted.kt` | fixed |
| ☑ | The approvals e2e test checked notices it never read, so it could not fail. The test phone now drains its channel for the window; fails when the winner filter is broken | `testkit/tests/approvals.rs` | fixed |
| ☑ | With `--log`, the daemon's own notes still went to stderr, which the Windows service has not got. They go to the file as `note …`; e2e test | `collied/src/{main,daemon}.rs` | fixed |
| ☑ | The identity-mismatch error named `collie reset-store`, which does something else. It now says what does work | `collied/src/network.rs` | fixed |
| ☐ | The rest of round-0 §3.6, §6.1 and §10.2 (lock leaks, v1/v2 adapter bugs, …) | see the audit | each to be verified |

## Phase B — performance of the streaming path

Round-0 §5.1, §5.2 and §5.4: per-token clones and re-encoding in the worker,
full messages broadcast on every flush, `synchronous = FULL`, a thread per
store open, a full `view()` per frame in `mobile-ffi`, and a 5 s timer per
host while the phone is away. These need measuring first: a reproducible
benchmark of one long streamed reply, end to end.

## Phase C — setup and operations

Claude #1 and round-0 §2.3 and §9:
- a shared config crate;
- a default data directory;
- `--help` everywhere;
- `collie init` and `collie doctor`;
- `service start|stop|logs`;
- a readiness check before `collie update` declares success;
- an empty state on the phone for a host without agents;
- the first host added without typing an IP.

## Phase D — Android and desktop UX

Claude #2 and #3 and round-0 §6.2, §6.3 and §7:
- a window theme that matches the UI, so there is no dark flash at launch;
- the theme in Collie's own colours;
- Android lint in CI;
- Markdown defects;
- copy, highlighting and jump-to-bottom;
- terminal copy and scrollback;
- desktop trackpad mode;
- scrolling inside tall items in `collie-desktop`;
- a licences screen.

### UI, as Gemini designed it

Gemini drew the session (light, dark), the hosts and the inbox, and wrote
the motion spec; Claude built them, and Gemini reviewed the result twice
(see design.md, 2026-12-11). Deferred, with Gemini's agreement: syntax
highlighting, the footer under each agent message.

### First UI pass (done while Gemini's quota was out; reviewed since)

- ☑ The theme in Collie's own colours, from the mark: charcoal ink on warm
  cream, and the same pair reversed in the dark. One accent, an amber taken
  from herdr's orange, for what waits on the user. Every Material token is
  set, so none falls back to Material's purple. Typography is built once.
- ☑ The window and the Android 12+ launch screen use the app's surface (a
  day/night pair), so the old dark flash before a light UI is gone.
- ☑ Hosts:
  - each host is a card with a status dot and a one-line summary of how it
    is reached ("直连 · 30 ms");
  - its agents and repositories show as chips;
  - a connected host without agents says so, and names the `collie.toml`
    table to add;
  - the desktop button is a tonal button;
  - "Remove" moved into an overflow menu (what it means for learned hosts is
    still on Gemini's list);
  - adding a host is behind "+", in a sheet that explains that any one host
    is enough; with no hosts at all, the screen explains and offers the
    same field;
  - the stray `core 0.1.0` became a quiet "Collie 0.1.0".
- ☑ Inbox: when no connected host has agents, an empty state says so and
  what to add. The plain empty state points at "New session".
- ☑ Terminals: a title that is only a program's path shows the program's
  name (`pwsh`, not `C:\Program Files\…\pwsh.exe`); tested.

## Phase E — architecture (research, then the user decides)

These would reverse decisions the user confirmed in `design.md`; each gets a
written comparison (measured where possible) and a recommendation before
anything changes:

- **Terminal route A**: the VT on the host (libghostty-vt, Zig) and row
  diffs, against a pure-Rust VT on the clients over hc's byte stream
  (scrollback, selection and links come for free; Zig goes).
- **The link**: four TCP connections per peer, against one connection with
  a prioritised mux.
- **Schema and storage**: one `SCHEMA_HASH` for the wire and the session
  databases (a wire change empties every history), against separate wire
  and storage versions, and how strict the wire should stay.
- **Cross-host deadlock probing**: keep it, or replace it with bounded waits.
