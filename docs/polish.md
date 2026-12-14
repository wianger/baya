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
| ☑ | A coordination wait the agent cancelled still took the resource when granted, and held it until the worker ended. The MCP server now aborts a cancelled call, and the worker gives back a grant no one is waiting for. Runtime and e2e tests fail without it | `acp-worker/src/{runtime,mcp}.rs` | fixed |
| ☑ | A probe's late answer could act on a newer connection to the same session; a terminal screen that had ended was handed to the next viewer. The answer now carries its connection's generation; a viewer holds its screen weakly and an ended one is never reused (unit test) | `collied/src/{daemon,sessions}.rs`, `front/terms.rs` | fixed |
| ☑ | A subagent's session-wide updates (commands, mode, title…) were taken as the main session's; one subagent became two entities under different IDs; a v1 agent asking two permissions at once was shown running after the first answer. Tested in v1, v2 and the runtime | `acp-worker/src/{v1,v2,client_v1}.rs` | fixed |
| ☑ | v2: one refused prompt of several queued for a turn failed the whole turn while the others ran. It fails only when all are refused; otherwise a warning | `acp-worker/src/client_v2.rs` | fixed |
| ☑ | A session message streamed without its sender kept "from session ?" after the whole message named it. The role a whole message names is merged in (tested) | `acp-worker/src/fold.rs` | fixed |
| ☑ | A resumed v1 session dropped its commands, mode, options, title and usage with the replayed history. State updates are taken during replay (tested) | `acp-worker/src/client_v1.rs` | fixed |
| ☑ | v1 unlabelled chunks shared one open message across subagents and speakers, every user chunk was a message of its own, and an agent started again minted IDs that overwrote the earlier agent's messages. Open messages per session and speaker; minted IDs per agent (tested) | `acp-worker/src/v1.rs` | fixed |
| ☑ | A v1 agent's terminals were never recorded: a tool call's terminal was a bare placeholder. Each terminal call records what it showed (command, cwd, host terminal, output, exit); the v1 terminal test checks it | `acp-worker/src/{v1,client_v1}.rs` | fixed |
| ☒ | Gemini: v2 `null` for a config/mode field should be ignored, not clear it. Rejected: the v2 schema says `null` clears or unsets | `acp-worker/src/v2.rs` | rejected |
| ☒ | Gemini: a worker that died mid-write could look "Starting" while holding claims. Rejected: records are written atomically; only a worker from an older build could | `collied` | rejected |

## Phase B — performance of the streaming path

Round-0 §5.1, §5.2 and §5.4: per-token clones and re-encoding in the worker,
full messages broadcast on every flush, `synchronous = FULL`, a thread per
store open, a full `view()` per frame in `mobile-ffi`, and a 5 s timer per
host while the phone is away. These need measuring first: a reproducible
benchmark of one long streamed reply, end to end.

`cargo xtask bench` (`testkit/tests/stream.rs`) is that benchmark: the fake
agent streams thinking and a reply through a real worker, collied and the
phone's engine. `COLLIE_BENCH_CHUNKS`, `_PACE` (chunks a second),
`_HISTORY` (turns before) and `_FOLLOW=0` (phone not following) vary it.
Figures below: 32 cores, WSL2; "paced" is 2000 + 2000 chunks at 200/s.

| | Item | Where | Check |
|---|---|---|---|
| ☑ | The worker copied, compared and encoded the whole message for every chunk: quadratic (32 000 + 32 000 chunks, 7.6 s of worker CPU). Messages grow in place; the batcher keeps changed keys and streamed bytes; versions are copied out once per write. 2.5 s, linear | `acp-worker/src/fold.rs`, `store-sqlite/src/batch.rs` | measured |
| ☑ | A delta was sent after the written message that included it, so every follower asked for a snapshot and resubscribed every 4 KiB (Gemini's review). Live frames go first; runtime test | `acp-worker/src/runtime.rs` | fixed |
| ☑ | A worker ran a thread per core for one session: a third of its CPU at a model's pace went to waking them. One thread: 1.17 s → 0.75 s paced. Its writers are now waited on at exit, so the last reply is not lost (Windows CI) | `acp-worker/src/{main,serve}.rs` | measured |
| ☑ | The phone rebuilt, converted and compared the whole session every frame: 1.1 ms a frame with 201 turns of history. The reducer stamps changes; the app is told only what changed. 0.4 ms; property-tested | `core-reducer`, `mobile-ffi` | measured |
| ☒ | One write instead of two per IPC frame (Gemini): no measurable change, not kept | `ipc-local` | measured |
| ☒ | Capping collied's runtime threads (Gemini): no measurable change on the host, not kept | `collied` | measured |
| ☑ | Profiled (samply): our fold, mapping and runtime were under 5% of the worker; a third was syscalls, a fifth one socket write per chunk. collied's arbiter link was sent every delta and dropped them (Gemini): it now subscribes to events only. Unfollowed, collied + engine 270–310 → 30–40 ms | `acp-worker/src/runtime.rs`, `Subscribe.live` | measured, test |
| ☑ | Deltas to followers merge when they continue each other and go out every 16 ms, always before anything else a follower is sent. Followed at 200 chunks/s: worker 0.75 → 0.30 s, collied + engine 460 → 155 ms; flat out 1.15 → 0.5 s | `acp-worker/src/streamed.rs` | measured, tests, mutation |
| ☒ | The rest of the worker's time is agent-client-protocol's actors and its two-pass JSON parsing (text → Value → types): the library's, kept (Gemini) | `agent-client-protocol` | profiled |
| ☑ | Every turn's end re-indexed the session from its whole log: host CPU per 50 short turns grew 180 → 840 ms by turn 250. Only what the turn added is indexed, one update of a session at a time (Gemini: text before the entry; no older update after a newer one). Flat at ~130 ms; tested against a full rebuild | `store-sqlite/src/reconcile.rs`, `collied/src/daemon/clients.rs` | measured |
| ☒ | `synchronous = NORMAL`: the worker writes a batch at most every 250 ms, and the flat-out run is bound by the agent, not by fsync; FULL keeps the last batch through a power loss. Kept | `store-sqlite/src/db.rs` | measured |
| ☒ | A thread per store open: collied opens a log on connect, on a pending-approval read and at a turn's end; with the indexing above, a turn's end costs ~1.2 ms in all. Not worth a pool | `store-sqlite/src/db.rs` | measured |
| ☒ | The 5 s timer per host while away: already gone, links are checked every 120 s while the app is away | `mobile-ffi/src/engine` | checked |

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

| | Item | Where | Check |
|---|---|---|---|
| ☑ | `collie-config`: `collie.toml`'s types and strict parsing (collied's before), `[tailnet]` included (net-tailscale's `TailnetConfig` is a plain runtime value); `collie-desktop` stops parsing its own lenient copy | `crates/collie-config` | tests |
| ☑ | A default data directory, `~/.collie` (`%LOCALAPPDATA%\Collie`): `--root` is an option everywhere; `collie` uses the service's when installed. Not XDG: the directory holds the user's file beside the stores (Gemini) | `collie-config`, every `main.rs` | tests |
| ☑ | `-h/--help` on all four programs; a mistake prints the usage line and points there | every `main.rs` | run |
| ☑ | `collie service start|stop|logs`; the systemd unit names its data directory as `WorkingDirectory`, as the Windows task did | `collie-cli/src/service.rs` | tests |
| ☑ | `run/status.json`: how the collied holding the directory stands (version, agents, Tailnet), true while its pid holds the lock. A file, not a local socket (agreed with Gemini); the holder record is written atomically | `collie-config/src/status.rs`, `collied/src/main.rs` | e2e |
| ☑ | `collie update` waits up to 30 s for the new collied at the new version, else puts the old programs back; then reports where it stands on the Tailnet | `collie-cli/src/ready.rs` | tests, mutations |
| ☑ | `collie init` (users from tailscaled, agents from `PATH`) and `collie doctor` (config → agents on the service's `PATH` → Tailscale → service → collied). `[tailnet].users` stays required: hosts are tagged, so they have no owner to default to (Gemini) | `collie-cli/src/setup.rs`, `net-tailscale/src/this_node.rs` | tests, run here |
| ☑ | Found on the way: a peer was named by its host name from `status` but by its MagicDNS name from `whois`; both use the MagicDNS name, which is unique and what resolves. The Linux service kept the shell's fnm `PATH`, which dies with the session | `net-tailscale/src/identity.rs`, `collie-cli/src/service.rs` | tests |
| ☑ | The phone: the empty states for hosts without agents already existed; they and the add-host hint now point to `collie doctor` and the name `collie init` gives, not to editing TOML | `apps/android` strings | lint |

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

### Second pass (2026-12-11, each item decided with Gemini first)

| | What | Where | Checked by |
|---|---|---|---|
| ☑ | Android lint in CI; a warning fails it; every finding fixed or suppressed with why | build-logic, ci.yml | CI |
| ☑ | Markdown: tables sized by content (48–220 dp), GFM alignment; list markers as wide as needed, task lists drawn; autolinks; only http(s)/mailto open (a relative link threw); images never fetched; quote bar drawn, not measured; markers and code headers left out of a selection | `ui/Markdown.kt` | unit + Robolectric layout test, both themes |
| ☑ | A failed send gives its text back; attachments named by their provider; images decoded to fit the screen; Abort asks when it would drop queued prompts; no empty menu | `feature-session` | unit (image sizing) |
| ☑ | Diffs: one text, 40 lines until opened, copy button | `Timeline.kt` | unit |
| ☑ | A finished agent reply copies whole, as Markdown | `Timeline.kt` | unit |
| ☑ | Syntax highlighting shared by desktop and phone: `code-highlight` (tree-sitter), UTF-16 offsets over UniFFI, the ui module given a highlighter by the app; Kotlin (our query) and Dockerfile added, C++ coloured as C, diffs by line prefix; SQL, Swift, Zig left out for size | `crates/code-highlight` | unit in each layer, layout test |
| ☑ | Jump to the newest entry: already there ("Latest" / "New output") | `SessionScreen.kt` | — |
| ☑ | Terminal copy and scrollback: built as Phase E-B (history over Bulk, scrolling and fling, links, long-press selection with handles and Copy) | `term-vt`, `collied`, `core-reducer`, `term-render`, `mobile-ffi`, `feature-terminal` | unit, pixel, e2e; on the phone still to try |
| ☑ | Desktop trackpad mode: relative pointer with a capped speed gain, tap/two-finger tap/tap-drag/two-finger scroll; touch one tap away, per host | `feature-screen`, `moonlight-bridge` | unit (gestures), mutation |
| ☑ | Scrolling inside tall items in `collie-desktop`: pages move inside an item, then cross to the next | `desktop-tui` | unit (frames) |
| ☑ | A licences screen: the app's GPL-3.0, notice and source first; native, Rust (generated by android-build), Android (AboutLibraries plugin, no UI) and fonts and icons; full texts reflowed | `app`, `xtask` | unit, Robolectric over the real assets, on the phone |
| ☑ | Terminals tab after the inbox (Gemini's design, GPT's review): every linked host followed and grouped under the shared `HostHeading`, rows in `CardRow` cards, titled by name → program-set title → folder → program with `#n` for alike ones, program · path beneath, size dropped; ending moved to a ••• menu with a confirmation; the dark "+ 新终端" button opens a sheet in Collie's own controls. `TabTopBar`, `CardRow`, `HostHeading` (in `:ui`) and `reach` (in `:core`) are shared with the inbox | `ui`, `core`, `feature-terminal`, `feature-inbox` | unit (titles), phone |
| ☑ | Refusals are typed (`Reply::Refused(Refusal { why, detail })`): the phone says each in the user's language, fields only where the user needs them (an agent, a path, a repository, a host); the host's English detail is for logs, shown only for an agent's words, a launch or desktop failure, or `Other` | `core-schema`, `collied`, `mobile-ffi`, `core`, features | e2e asserts codes |
| ☑ | Turn times: `TurnStarted`/`TurnEnded` carry the host's wall clock, `TurnEnded` the monotonic `elapsed_ms`; turn ends stay in the timeline and close turns on the phone; the reply footer reads “17:16 · 12 秒 · 编辑了 …” | `core-schema`, `acp-worker`, `core-reducer`, `mobile-ffi`, `feature-session` | tests; phone after host deploy |
| ☑ | New-session sheet in Collie's own controls (`ChoicePill`, `Field` in `:ui`, `SegmentedPill`); an error clears on any edit | `ui`, `feature-inbox` | phone |
| ☑ | Composer after OrZen (one morphing layout, quiet mode label, model placeholder) and the reply footer (edits the agent reported, copy) | `feature-session` | unit (turn edits), phone |
| ☑ | Streaming reply: Markdown parts compared by source (+ link definitions) so unchanged blocks skip; selectable only once complete. Worst case 35% → 4.6% janky, realistic 0.76% → 0.54% | `ui`, `feature-session`, `testkit` | unit (parts), gfxinfo on the phone |
| ☑ | Remote desktop zoom: pinch 1–4× in both modes (trackpad: pinch or scroll decided once), phone-owned absolute pointer, view follows it out of an 18% band, Fit button while zoomed | `feature-screen`, `moonlight-bridge` | unit (viewport, gestures), mutation, phone |
| ☑ | Remote desktop streams the host's screen as it is (was an empty virtual monitor); the PC keeps its sound | `screen-sunshine`, `feature-screen` | e2e, Windows, on the phone |
| ☑ | Predictive back: the system gesture previews going back (the screen shrinks and slides over the one beneath, solid until the last stretch). The three tabs and their bar are one destination, so the inbox under a gesture is already laid out with its bar; the licence text scrubs back to the list. Open and back motion live in one place | `app` | screen recordings on the phone (commit, cancel, tab back, licences) |
| ☒ | Baseline profile, decided against by measurement. Cold start, median of 10 on the Pixel: verify 222 ms, today's library-only profile 169 ms, everything AOT (`speed`, the ceiling a profile can reach) 205 ms. First use (cold process, open a session, scroll, back): 2–3 janky of ~200 frames either way, p90 8 ms. A generator module would buy nothing measurable | — | `cmd package compile` A/B, `am start -W`, gfxinfo |
| ☒ | Compose stability config, decided against from the compiler reports (`-Pcollie.composeReports`, kept): every named restartable composable already skips (strong skipping); the unstable parameters are the `Collie` facade and core data classes compared by identity, and the core keeps identity where it counts (only upserted sessions are rebuilt; timeline entries are kept). A blanket config would also have declared stable what is not (`LiveTerminal`, collections) | build-logic | compiler reports |

### Round-0 leftovers (2026-12-12, decided by Claude, Gemini and GPT)

| | What | Where | Checked by |
|---|---|---|---|
| ✗ | Remote desktop quality presets. Kept fixed at 60 fps / 20 Mbps: the stream is direct-only, a desktop is mostly static so 20 Mbps is a ceiling, Moonlight latches the bitrate per stream, and nothing in use asks for a data saver; 120 fps would double encode and decode power for little. Revisit only with a measured case | `feature-screen` | — |
| ☑ | Mute on the remote desktop: a speaker button in the stream's controls silences the host's sound on the phone only (`AudioTrack.setVolume`, the sound keeps flowing, the host's own playback unchanged), remembered per host and set before the first sample, so a muted stream never pops | `moonlight-bridge`, `feature-screen` | build; phone |
| ☑ | The camera cutout: the picture is fitted to the panel less the cutout, kept centred and moved only as far as it must (a 16:9 desktop on the Pixel does not move), and the stream's resolution is taken from the same safe size; the controls and the stopped screen are padded clear of it | `feature-screen` | unit (`fitted`); phone |
| ☑ | Special keys: one row that always fits, Esc Tab Ctrl ← ↓ ↑ → ⋯, with no sideways scrolling that hid the arrows; the arrows repeat while held (400 ms, then every 50 ms) with the latched modifiers kept until let go; ⋯ opens a palette above the row (Alt and Shift latches, Home End PgUp PgDn, symbols, F1–F12, keyboard, paste) that closes after a key and is lit while a latch on it is armed. No Ctrl-C key: latched Ctrl then c | `feature-terminal` | build; phone |
| ☑ | The terminal above the keyboard: the keyboard shrinks only the view, never the program's grid (only Take over resizes it). Found: a smaller view lost a cursor near the top, and a cursor revealed in a short view drifted into "reading history" once output scrolled two lines at a time. A resize now follows the cursor (not while a selection holds the picture), and the view's top is held one of three ways: following the bottom, on the screen where the cursor put it (moving with the screen), or on a row the person scrolled to | `term-render` | unit, pixel |

## Phase E — architecture (research, then the user decides)

Researched from the code with Gemini (user-facing consequences) and GPT
(counts from the code), 2026-12-12. The user then asked the three of us to
decide, strictly by the principles and without regard to what was already
built. Three rounds, with QUIC, a host-side pure-Rust VT and self-describing
storage put on the table, ended in this, which is what gets built, in the
order A, C, D, B:

| | Decision |
|---|---|
| **A** Storage ☑ | Two fingerprints in `core-schema`: `WIRE_HASH` (the channels, checked by Hello) and `EVENTS_HASH` (`EventKey`, `Persisted`), which the host session logs and the phone mirror record with their own layout versions. A mismatch refuses and `reset-store`: no migration, no defaults, no reading old rows (JSON with `serde(default)` was proposed and rejected as backward compatibility). Private storage records were ruled first, then dropped once counted: mirroring ~60 event types and both conversions (~1,500 lines) buys only surviving a wire rename, under zero compatibility; no third domain layer either, `core-schema` is the model both reducers run on. |
| **C** Link ☑ | Four TCP connections stay (one mux has cross-channel head-of-line blocking; QUIC adds a second encryption layer, certificates and UDP-over-DERP). The channel set becomes a property of the peer's role in the transport: host to host carries only Control, so hosts open one connection, not four. |
| **D** Coordination ☑ | Probing stays: a cycle tells an agent which dependency to break, a timeout does not. Waits take an optional deadline with its own outcome (a human approval may legitimately take hours). Pending waits are registered, under their own request identity, before probing, so two edges closing one cycle see each other; the cycle is revalidated and only a deterministic victim's host withdraws its edge, never both. Inconclusive cross-host waits are re-probed with backoff. A timeout never releases a resource its owner still holds. Built: a wait being admitted is proposed while its probes run, and a wait that meets one refuses itself (both may, as neither is made yet); made waits whose chain leaves the host are probed again from 2 s, doubling to 60 s, hops 16 doubling to 255, over made waits only; the greatest session of a cycle found then gives way, its host ending its waits toward the next session as deadlocked and withdrawing them from the host they were forwarded to. |
| **B** Terminal ☑ | Ghostty stays on the host: it clusters graphemes as hc does (mode 2027) and has Kitty graphics and hyperlinks; Alacritty measures width per scalar. Scrollback, selection and links are built now: hc owns durable history (`terminal.attach` with history), the host VT is seeded from it and owns the row model (wrap bits, graphemes, links computed once); Ch2 carries live diffs and a history generation (invalidated by resize, repaint and reconnect); Bulk serves bounded, interruptible history pages by stable row id, so a long scroll never delays keystrokes; the phone caches nearby pages, selects by long-press with handles across pages, and freezes the selection while output continues. Built in three steps (B1 host, wire and Bulk; B2 the phone's viewport, scrolling and links; B3 selection), after a second round on the details: an engine for every live terminal from the moment the host lists it, on a fixed pool of VT workers (round-robin, bounded per turn), hc credited only for bytes consumed, parsing apart from building rows; row ids from two counters patched into Ghostty's page list (`pruned_rows`, `history_revision`), not estimated; history pages read on the engine's worker after the live scan, viewport restored, own style and link tables, bounded in cells and bytes, typed outcomes, unavailable on the alternate screen; a resize starts a new history generation; OSC 8 extracted on the host, plain URLs found on the client over logical lines; scroll on the alternate screen goes to the program (mouse, or cursor keys under mode 1007); a one-column pad before a wrapped wide character, copied as nothing; no per-row "lossy" mark, as hc's replay has no boundary (measured: it drops soft wraps and OSC 8). |

The research that led here:

### 1. Terminal: libghostty-vt on the host, or a pure-Rust VT on each client

- **Today.** `term-vt` (520 lines over libghostty-vt 0.2.2) keeps the one
  screen; clients get `TermSnapshot`/`TermDiff` rows at up to 60 Hz and only
  rasterise. Cost: Zig 0.15.2 in CI, a vendored resize fix, Windows 2022
  runners, about 144 s of release build-script time.
- **The alternative.** `alacritty_terminal` or `wezterm-term` on the phone
  and in collie-desktop, fed hc's raw bytes. Scrollback and selection come as
  library primitives; Zig goes.
- **What the alternative costs.** A flood (a build log) travels byte for
  byte over cellular or DERP instead of collapsing to dirty rows; a reconnect
  replays a byte backlog instead of one snapshot; resize ordering, slow
  readers and hc's grapheme widths must be matched on every client, so CJK
  and wide characters can render differently on phone and desktop. Android
  still needs its own selection gestures and clipboard either way.
- **Bytes.** In the golden fixtures, 667 raw bytes became 1,660 frame bytes
  (a 1-byte echo is 57 bytes; a 139-byte repaint is 54). Small interactive
  output costs more as rows, floods cost far less; the fixtures are too small
  to settle DERP bandwidth.
- **Recommendation: keep.** Scrollback (bounded `terminal.read` history as
  pages), selection on the existing grapheme and wrap data, and OSC 8 links
  fit on top of the row protocol. If Zig itself becomes the problem, compare
  a pure-Rust engine *on the host* against the golden tests; that changes no
  wire.

### 2. The link: four resident TCP connections, or one with a mux

- **Today.** Ch0 control, Ch1 live, Ch2 terminal, Bulk; grouped by
  `ConnEpoch`, torn down together. Cost: four handshakes and `WhoIs` checks,
  eight reader/writer tasks and a supervisor per peer. Only Ch0 heartbeats
  (15 s in front, 120 s in the background), so idle links cost the radio
  nothing extra.
- **One mux.** Simpler grouping and teardown, but needs fragmentation,
  per-channel flow control and fairness, and a lost packet stalls every
  channel at once: a 1 MiB blob chunk holds the line for about 840 ms at
  10 Mbps, during which keystrokes and approval answers wait.
- **Evidence.** The loopback test moves 256 MiB on Bulk while all 40
  control/terminal echoes stay under 100 ms. DERP already shares one path
  underneath, so the gain there is smaller, but direct paths keep it.
- **Recommendation: keep.** It is built, tested, and isolates what the user
  feels (typing, approvals) from what they wait for (history, files).

### 3. One `SCHEMA_HASH`, or separate wire and storage versions

- **Today.** One hash over ten wire roots also stamps every host session
  database (`store-sqlite/src/events.rs`). 19 commits have changed the
  contract; recent ones (refusal codes, desktop controls) touched only
  control messages, yet each emptied every history through `collie
  reset-store`.
- **The change.** Keep the wire exact (Hello still refuses any mismatch),
  and keep the worker's own hash. Add a storage fingerprint over what is
  persisted (`EventKey`, `Event`) for the host databases, and one for the
  phone's mirror. A control-only change then keeps every history; a change
  to persisted events still refuses and resets, as now.
- **Zero compatibility still holds**: no migrations, no reading old
  formats; the split itself costs one last reset.
- **Recommendation: change.** It is the one current choice users would feel
  at every update.

### 4. Cross-host deadlock probing, or bounded waits only

- **Today.** Before a wait edge is added, `Arbiter::chase` walks the wait
  graph; paths leaving the host send a `Probe` (16 hops, 2 s a hop, about 60
  lines of forwarding in `hosts.rs`). The two-host e2e finds `E → R → D → E`
  in under 2 s. Timeouts, exhausted hops and two edges closing one cycle at
  once are allowed misses.
- **Timeouts only.** Less code, but a cycle shows up minutes later as a
  plain timeout, indistinguishable from a slow test run, and a fixed limit
  interrupts legitimate long work and approvals.
- **Recommendation: keep, and add** a deadline the calling agent may pass
  to `session_wait` and resource waits, with its own outcome and clean
  cancellation, so the allowed misses end too.

## Phase F — the final round (2026-12-13)

Before release, GPT and Claude each reviewed the whole product from the
code; Claude checked every claim against the code, and Gemini (on the web:
the local quota was out) ranked the confirmed list and challenged the
fixes. Each fix starts from a test that fails without it.

| | What | Where | Checked by |
|---|---|---|---|
| ☑ | The release command took every option after `--` as a file to attach, and the last dry run (2026-12-11) had failed. Options now come first; the dry run assembles and checks the exact command and prints it; the notes give the README's setup order (`init` was missing); attestation is tried once more on a transparency-log error; a manual run is a dry run | `release.yml` | dry run |
| ☑ | A link or word on a wrapped line's later rows: finding the line subtracted below zero (debug panic, release stopped early). Now a pure, tested function in core-reducer | `core-reducer/selection.rs` | unit |
| ☑ | `reset-store` listed snapshots as "kept, with any work in them", while the spec makes them disposable and collied deletes them. It now deletes a stale session's snapshots itself and says so, and lists its worktrees as kept; `vcs::discard` (git/jj removal, else the directory) serves it and collied alike | `collie-cli`, `vcs` | test |
| ☑ | The phone's mirror saved each batch on its own blocking task: a later batch could commit before an earlier one, and resuming from the highest sequence skipped the gap for good. Now one writer thread does every read and write in the order asked; `mirror.db` (layout 3) keeps how far each session reaches without a gap, committed with the events, and a session whose write failed stops moving it until it is read again. A full inbox from a host drops the sessions it no longer has (deleted while the phone was away), and a session gone stays gone whatever answers are still on their way (the new test caught a late "no such session" overwriting it) | `mobile-ffi/engine/mirror.rs`, `store-sqlite/phone.rs` | unit (writer, store), engine e2e |
| ☑ | A pending approval asked live while the host was still reading the session's log was withdrawn from every phone when the older read came back without it. What the devices are shown is now its own pure record (`daemon/approvals.rs`), told by the live events and by the read, answering with what the devices must hear: whatever was heard live after the read began outranks it either way (a decision is not brought back, a question is not withdrawn) | `collied/daemon/approvals.rs` | unit; approvals e2e |
| ☑ | A store format change made the new collied refuse its stores before it reported ready; `collie update` then rolled back to a build that sees nothing stale. collied now checks for stores another build wrote before it opens any, and stops with its own exit code (3), leaving why in `run/stopped.json`, which outlives it and is cleared by the next collied that runs; every other stop before running leaves its reason there too. systemd does not restart it for that (`RestartPreventExitStatus`). `collie update` reads the reason (only one dated after its restart): stale stores keep the new programs and it says to run `collie reset-store`, which then starts the service and waits for it; any other reason rolls back. `doctor` shows the reason | `collied/main.rs`, `collie-config/status.rs`, `collie-cli` | unit (ready, update), e2e (`workers`) |
| ☑ | An update stopped midway could leave a mixed install that then reports itself current; on Windows `collie` itself can be missing for a moment. Each release now goes into an immutable `versions/<x.y.z>/`, `active.json` (replaced whole) says which runs, and permanent launchers (`collie-launch`) installed once run it; a version is on trial for collied alone until it comes up, and the next update decides one left undecided; every program pins its version directory, and only unpinned ones are removed. reset-store refuses from any version but the one installed (design.md 实现记录 2026-12-13) | `collie-config/install.rs`, `collie-launch`, `collie-cli/update.rs` | update tests, launcher binary test |
| ☑ | Workers replied "accepted" before the write that records it. Prompt, Steer, Cancel, Abort and Resolve replies are now held until the request's effects are written and the agent told; a failed write refuses them ("the session's log could not be written") before the worker stops. SetConfig already answers with the agent's own answer | `acp-worker/runtime.rs` | runtime tests (a failing store) |
| ☑ | Coordination: a late reply from a worker's previous incarnation could complete a new request (ids restart at 0); a delayed reprobe could withdraw a newer wait between the same sessions; cancelling an MCP wait left its edge; a failed read turned a wait into forever and deadlines started after admission; a second wait by the same session on the same resource queued behind itself; a hand-over could close a local cycle no one checked. (Done: a second wait of a session for a resource it waits for is refused; a hand-over ends the wait behind it that now closes a cycle; every ticket names the worker connection that asked, so an answer for a replaced worker, local or forwarded, is dropped — two-host e2e, fails without it; a background reprobe acts only if the wait it probed still waits, ends only waits already made when its probes went out, and withdraws a forwarded wait on the other host by the number it was asked as (`Request::Session.asked`, `Notice::Withdraw.asked`) — no test reaches the background give-way: it needs a cycle past 16 hops or through a host out of reach at admission; a cancelled MCP call is withdrawn at the arbiter (`FromWorker::Withdraw`): it leaves the resource queue, the local session wait or its admission, and a forwarded wait is ended on the other host (`Notice::CancelWait`), each answered `Cancelled`, the worker still giving back a grant that raced it — worker test and e2e `a_cancelled_wait_leaves_the_queue` fail without it; the forwarded path has no test of its own; a wait check that cannot read its target is told apart from one still pending: checked again each second while the target lives, refused once it is gone (a dead session whose log could not be read was waited for forever); a wait's limit counts from when collied received it, probes included — unit test for the unreadable log) | `collied`, `acp-worker` | worker and two-host tests |
| ☑ | A failed live subscription looked like a stopped session (offering Resume for a live worker). `LiveDown::Ended` now says `Stopped` or `Failed(why)`, collied probing the worker once the watch ends; the phone shows a failed watch as syncing and watches again after 1 s, doubling to 30 s |  `collied/front/live.rs`, `mobile-ffi` | engine test |
| ☑ | An upload not yet in a sent prompt could be collected while its draft waited, and the prompt went out without it. The worker now keeps every blob a prompt or steer refers to (`BlobStore::keep`: refreshed if there, false if not) before accepting it, and refuses with "no longer on the host: attach it again" when one is gone; once accepted, the logged prompt marks it | `collied`, `acp-worker` | e2e |
| ☑ | Android: Send was enabled while an attachment was being read and a send cleared files picked during it; a lock-screen decision whose link dropped mid-send stopped retrying; a quick close and reopen of the desktop could stop the new stream; a frozen selection lost rows across a resize. A picked file is listed (uploading) before it is read and a send clears only the files it carried; a decision refused for a passing reason (link lost, host or session starting, worker gone) is retried until it expires, and one that may have landed says so; each `ScreenStart` returns a hold that `ScreenPair` and `ScreenStop` name, so a late stop never ends a later stream; a selection keeps the history of the generation it froze until it ends | Android, `mobile-ffi` | unit, phone |
| ☑ | `collie screen setup` could stop midway with Sunshine stopped; doctor checked the shell's PATH (not the service's) on Windows and not acp-worker or hc. (Done: `service install` and `start` said "started" when collied exited at once; they now wait for it and say how it came back, or why it stopped) Now a step that fails while Sunshine is stopped starts it again if it ran before, and says so; doctor reads the login PATH from the registry on Windows (system then user, expanded), and checks the acp-worker beside the collied the installation runs and `[terminal] hc` on that PATH | `collie-cli` | unit, both hosts |
| ☑ | A jj snapshot took the newest sibling of the duplicated commit; an index rebuild published its sequence before its text. The copy is now the one commit jj's report names through a marked `commit_summary`; a full rebuild writes its entry at sequence 0, then the text, then the real sequence, so one cut short is rebuilt by the next reconcile | `vcs`, `store-sqlite` | unit |
| ☑ | collie-desktop: Enter dropped a draft the worker refused; sustained output could starve painting; a session that ended between scans stayed stale. A refused prompt or steer goes back into its input, before what was typed since; a batch of events ends once the frame is due, however much more waits; each scan reads on the logs that changed (time and size of the log and its WAL) while no worker of theirs was followed | `desktop-tui` | unit |
| ☑ | A failed terminal kill was only logged; a paste over the frame limit closed the whole link; four blob downloads held Bulk shut and nothing sent `Cancel`. `Kill{id}` is answered by `Killed{id, result}` and the app's dialog shows a refusal; the phone sends input in frames of at most `MAX_INPUT`; the host reads every request while blobs go, queueing only blobs past four (cancellable while queued); the phone cancels a fetch the app stopped waiting for, or one that overran its size | `collied`, `mobile-ffi` | engine test |
| ☑ | `Reply::Worker` put the whole worker IPC reply on the network wire: an IPC-only change moved `WIRE_HASH`. Now `Reply::Turn{turn, queued}` for a prompt or steer and `Done` for the other commands; collied maps the worker's refusals to `Refused` kinds | `core-schema`, `collied` | contracts |
| ☑ | Docs: PROTOCOL.md (host↔host links are Ch0 only; Bulk no longer answers in order; scrollback rows; no `collie attach`), README (the desktop streams the main screen; port 27310; a Windows and a WSL host on one computer); two dropped stop errors in `screen.rs`. PROTOCOL.md also covers what this round changed on the wire (`asked`, `Withdraw`, `CancelWait`, `Turn`, `Killed`, `Ended{ending}`, the screen `hold`); design.md no longer names `collie attach`; both stop errors are logged | docs, `collie-cli`, `collied` | — |

## Phase G — the features §7 promised (user decision, 2026-12-13)

The final round found that design.md §7 keeps features that were never
built. The user decided to build them all before release, each designed
with Gemini and GPT first: importing an agent's own sessions
(`session/list` + `session/resume` / `session/load`); parallel runs
(several worktrees compared, then merged or discarded); a session's whole
diff, and committing or merging its worktree; `@` file mentions and
viewing the host's files; terminal images (Kitty graphics).

### G-1 Import (Claude's proposal, GPT checked against the code, Gemini on the design; agreed 2026-12-13)

| | What | Where | Proof |
|---|---|---|---|
| ☑ | v2 message identity: ACP gives user messages, agent messages and agent thoughts separate ID spaces, but the worker used the raw ID for all three, so an answer with the user's ID folded into the prompt, and a thought joined whichever answer shared its number. Every v2 message is keyed by (kind, ID); a thought is a message of its own; `MessagePart` goes. v1 keys by kind as well (its IDs are unique across kinds, so nothing changes there but thoughts), which keeps the v1 upgrade equal to v2; Collie's own prompt message takes the user kind, the bare UUID staying the v2 idempotency key | `acp-worker` | unit, equivalence |
| ☑ | v2 setup: stdio MCP servers are offered only when the agent advertises them (otherwise the session says it cannot work with other sessions); `Ready` goes once what came during setup is folded, and no command is taken before | `acp-worker` | runtime test (the ordering's own test comes with import's replay) |
| ☑ | Listing: `acp-worker list` runs `session/list` under the capability v1 or v2 names, following every page in one agent process (at most 2,000 sessions or 30 s; past that `complete` is false and one directory's are asked for). Deviation from GPT's paging worker: ACP cursors need not outlive their process, and a stateful browse for a rare action is more than the 2,000 cap leaves to gain. collied carries `Request::Importable{agent, only}` → `Reply::Importable{sessions, complete}`, each with the Collie session already bound to it (the index's binding, rebuilt from each log's meta) | `acp-worker`, `core-schema`, `store-sqlite`, `collied` | list tests, reconcile test, import e2e |
| ☑ | `Request::Import{agent, agent_session}` (cwd, title and extra directories taken from the agent's own listing on the host, not the client): a worker stages the session privately, resumes with replay (v2 `replayFrom: start` up to `replay_complete`; v1 `session/load`), folds the history without turn timing or approvals (unfinished tool calls marked interrupted, never succeeded), publishes, then answers `Created`. A refused replay fails the import, and leaves nothing behind | `acp-worker`, `store-sqlite`, `collied` | e2e |
| ☑ | A bound session never falls back to a fresh agent session (agreed with GPT and Gemini 2026-12-13). Only an unbound session calls `session/new`. A definitive refusal to reopen the bound one ends the worker, leaving `StateField::Unopened{why, gone}` in the log (cleared when it next opens) and keeping its queued prompts: `gone` for `ResourceNotFound`, `MethodNotFound`, `InvalidParams` or an agent that cannot reopen sessions at all (the phone offers "New session here", in the same agent and directory, and demotes Resume), not gone for `AuthRequired` (Resume stays the way on). Anything else (internal error, an unknown code, transport, a crash, a timeout) keeps the restart backoff: an agent that refuses then works seconds later is not stranded. v1 reopens with `session/resume` when advertised (no replay), else `session/load`. No rebind: a log stays bound to one agent session, whose message IDs it holds. collied answers a client's resume with the worker's own reason | `acp-worker`, `core-schema`, `collied`, `apps/android` | unit, e2e |
| ☑ | One Collie session per (agent, agent session): the index holds the binding (rebuilt from each log's meta), and an import returns the existing session instead of a second. Deviation: no cross-process reservation; collied is the only process that imports (collie-desktop creates no sessions), so one import of each at a time is held in collied, and the import indexes its log before it answers | `core-ports`, `store-sqlite`, `collied` | contract, e2e |
| ☑ | Phone: Import on a host → agent → its sessions by directory, newest first (unknown dates last), with a warning to close the session in the agent's own app. Deviation: collie-desktop has no import, as it creates no sessions: it reads the logs and follows the workers of sessions started elsewhere | `apps/android`, `desktop-tui` | UI |

Decided against: collied speaking ACP (ACP stays in acp-worker); a `from` field on `NewSession` (an import has no place, mode or prompt); a visible `import_pending` session that is deleted when replay fails; refusing an import because the agent's own app may have it open (no protocol tells, so the phone warns).

### G-2 Session diff, landing and discarding (Claude's proposal, GPT against the code, Gemini on the design; agreed 2026-12-13)

| | What | Where | Proof |
|---|---|---|---|
| ☑ | A workspace keeps where it came from, apart from its base commit: the repository, and the branch or bookmark it started from (none when detached). Direct sessions resolve their base with the backend's own head (jj: `@-`), not a hard-coded `HEAD` | `core-schema`, `store-sqlite`, `collied`, `vcs` | unit |
| ☑ | Diff without holding the patch: statistics from `--numstat -z` and raw metadata (binary, mode, symlink and submodule changes named), apart from the patch. `Request::Diff{session}` answers on Ch0 with a bounded summary, a revision token and the files a page at a time; each file's patch comes over Bulk, cancellable. Direct sessions' diffs say they include the user's own edits | `vcs`, `core-schema`, `collied`, `mobile-ffi` | unit, e2e |
| ☑ | `Request::Land{session, message, how}` for a worktree session whose worker is stopped (no resume, delete or second land meanwhile): commits what the worktree holds on its branch (respecting ignores, filters, LFS and line endings; the tree checked against the one reviewed), then integrates into the branch it came from without touching any checkout: fast-forward if it can, else a merge commit from `merge-tree --write-tree`, moved by compare-and-swap. A branch checked out anywhere is never moved: the commit stays on the session's branch, with how to integrate it. Conflicts, a moved tip or a dirty submodule refuse with the paths; a commit that succeeded with an integration that did not is reported as such. jj: finalize the workspace's change, fast-forward the bookmark or make a two-parent merge with `jj new --no-edit`, checking conflicts before moving it. `how`: integrate, or commit only | `vcs`, `collied`, `core-schema` | unit (git and jj), e2e |
| ☑ | `Request::Discard{session}`: a stopped worktree session's worktree and branch go, checked first for dirty, untracked, ignored and unlanded work (refused unless `force`); never the force-removal fallback snapshots use. The log stays, marked | `vcs`, `collied` | unit, e2e |
| ☑ | Landed and discarded sessions are marked in their log (`Landed{commit}`, `Discarded`) and cannot be resumed or landed again | `core-schema`, `collied` | e2e |
| ☑ | Phone: a session's changes (files with their counts, a file's patch on tap), Land (with the message, integrate or commit only) and Discard; collie-desktop shows the diff | `apps/android`, `desktop-tui` | UI |

Refined after `vcs::land` was written (GPT against the code, Gemini on the design, 2026-12-13):

- Only a land that brings the work into its branch (fast-forward, merged, already there) closes the session. Commit-only, a checked-out branch, no branch, conflicts, a moved branch or a hook-altered commit leave the commit on the session's branch and the session resumable: the agent can merge the branch in and land again, or the user merges by hand and landing again finds it there (that check comes before the checked-out one).
- Landing commits only on the session's own `collie-<id>` branch; afterwards that branch is deleted only if it still holds the landed commit (compare-and-swap). jj: the merge is made as `@` in the session's own workspace, so it is the one made, and the bookmark is checked after it moves.
- Order: integrate, then the mark (`StateField::Closed`, written by a one-shot `acp-worker close`, the only writer of a log; queued prompts dropped), then cleanup, best-effort and idempotent: cleanliness checked again first, never the forced fallback. A worker that finds its session closed does not run. Refused while another worker shares the workspace, and while another land, discard, resume or delete of it runs.
- Discard refuses unless `force`, naming what would be lost: uncommitted and untracked files, unlanded commits, and ignored files. jj forgets the workspace and keeps its changes (abandoning can rebase descendants), naming the change.
- A landed session's changes stay readable from its repository, base to landed commit.

Decided against: squash as the default landing (Gemini's): it loses the agent's commits and the ancestry that tells a landed branch; it can be an option later. A 2 MiB patch in a Ch0 reply: it blocks heartbeats and turns, and a cap after generating saves no memory.

### G-3 Parallel runs (agreed with G-2)

| | What | Where | Proof |
|---|---|---|---|
| ☑ | `Request::CreateRun{agents, repo, base, prompt}`: the base resolved once, the run's intent kept before any member starts; members are worktree sessions whose origin carries `run: (RunId, ordinal)`. Idempotent; members that fail are recorded with why, and the rest go on | `core-schema`, `store-sqlite`, `collied` | e2e |
| ☑ | Phone: a run's members side by side (state, files changed, lines, final reply); land one, discard others by hand (never automatically) | `apps/android` | UI |

Refined before building (Claude's proposal, GPT against the code, Gemini on the design, 2026-12-13):

- A run is kept in its own `runs.db` (store-sqlite, collied its one writer): the whole request (agents with their counts, repository, the base resolved to a commit once, the branch it named, the prompt) and each member (ordinal, agent, a `SessionId` chosen before anything starts, its stage, why it failed). Not `index.db`, which stays derived; not origins alone, which cannot hold members that never started. Each member's origin also says its run and ordinal.
- `RunId` is the client's: a retry with the same parameters answers what the first did; different parameters are refused. Worktrees are made one at a time (the repository's lock); workers launch beside each other. The reply comes once the intent is stored; members' progress follows as notices, so a run all of whose members failed is still seen.
- A host that stops midway marks members not yet started failed when it comes back, never starting them unasked. `CancelRun` stops the members not yet started; started ones go on as sessions.
- `Request::RunSummary` compares them on demand, off the daemon loop: each member's state, how its last turn ended, its last reply (an excerpt), its diff totals (a landed one's from the repository), how it ended for good.
- Phone: agents chosen with a count each (the same agent twice is two samples); a run shows as one entry in the Inbox, its screen a vertical stack of members with the comparison at a glance, each opening onto its session and its changes. Landing and discarding stay per member, by hand.
- Decided against: a pager of members (hides them from each other); the last reply on every inbox row (it cannot be rebuilt after a restart without reading logs, and grows every row); resuming unfinished members after a restart (spends the user's agents unasked); "discard the others" in one tap, for now: each discard is confirmed against what it loses.

### G-4 `@` file mentions and viewing the host's files (Claude's proposal, GPT against the code and ACP, Gemini on the design; agreed 2026-12-13)

| | What | Where | Proof |
|---|---|---|---|
| ☑ | A shared L2 file model: workspace roots (0 the workspace, then its extra dirs, labelled), enumeration by one walk that honours `.gitignore`/`.ignore` and skips `.git`/`.jj` (no `git ls-files`, which lists deleted and conflicted entries twice; no `jj file list`, which either snapshots the working copy or misses new files), fuzzy ranking (basename first, consecutive and boundary bonuses, shorter first), subtree and exact-path queries so nothing is undiscoverable past a scan bound, one scan per root shared and cached until the next turn ends. File URIs built on the host (Windows drives, UNC, spaces, `#`) | new L2 crate, `collied`, `desktop-tui` | unit (ranking, roots, URIs, ignore rules) |
| ☑ | Mentions are content blocks in place: a prompt is ordered blocks (`[Text "compare ", Resource a, Text " against ", ResourceLink b]`), never literal `@path` plus links appended. A text file is embedded (captured once at send, so a queued prompt keeps what it was sent with) when the agent supports embedded context (v1 `promptCapabilities.embeddedContext: bool`, v2 `session.prompt.embeddedContext: {}`), at most 32 KiB a file and 128 KiB a prompt, each file once however often mentioned; anything bigger, a directory, a binary or an agent without support gets a link. A mention that cannot be resolved fails the send visibly. The worker negotiates the capability inside each adapter, and attachments it cannot send fail the same way instead of a notice. Plain-text surfaces show `@name` | `core-schema`, `acp-worker`, `collied`, `mobile-ffi` | unit, e2e with the fake agent per version |
| ☑ | Structured drafts: text plus mention ranges, carried through prompt, steer, queued prompts, failed-send recovery and the desktop | `mobile-ffi`, `apps/android`, `desktop-tui` | unit |
| ☑ | Picker: `@` at the start or after whitespace or opening punctuation (never inside `a@b.com` or `foo@bar`); on a bare `@` at once the session's files in play (Changes, recent tool locations) under their own heading, then the workspace; the host ranks, the client refines what it has while the next answer is on its way, stale answers dropped by generation; a docked surface over the composer, never a dialog, the previous list kept until the next arrives (a thin progress line only past 120 ms). Rows: type icon, basename with matched letters tinted, parent path start-ellipsised, a trailing preview button. Chips drawn as tinted ranges behind plain text (no inline widgets, which fight IMEs), deleted whole at their edge with a tick, demoted to text when edited inside. Desktop: a bordered popup at the cursor, ↑/↓ or Ctrl-N/P, Tab/Enter, Esc | `apps/android`, `desktop-tui` | UI, unit |
| ☑ | Viewer: typed sources `Workspace{root, relative}`, `Absolute{path}`, `Revision{at, path}` (Changes opens the reviewed revision, which outlives a landed or discarded worktree; deleted files at base, renames on the right side, an expired revision said so), `Captured` (an embedded copy, beside "open current file"). Any readable regular file of the host's user (the trust model); devices, sockets and FIFOs refused before opening; agent links never fetched unasked. Bulk with bounded producers, back-pressure and cancellation while reading; a definite end for empty, binary, oversized and changed-while-read files; text cut on an encoding boundary at 2 MiB, a location past it read around that line or said unavailable. Phone: highlighted once off the main thread, one lazy item per line with a fixed gutter, shared horizontal scroll (none when wrapped; wrap remembered, on for Markdown and logs), search with count and next/previous, go to line, `path:42` centred a third down and tinted, line ranges to copy or mention, Markdown rendered with a source toggle, images on a neutral canvas with pinch and double-tap zoom, binaries described. File links routed in-app, structured locations kept (not re-parsed from strings) | `core-schema`, `collied`, `mobile-ffi`, `apps/android` | e2e, UI |

Decided against: links only (ACP prefers embedded content and the adapters only turn a link into a Markdown reference); viewing limited to the workspace (taps on toolchain, build and `/tmp` paths agents name are legitimate); shipping every path to the client (bandwidth, memory); a desktop viewer (the user has an editor beside it); chunked highlighting (breaks multi-line syntax).

### G-6 Agents run by hand in terminals (the user asked; Claude, GPT and Gemini proposed; the user decided 2026-12-19)

The user's report: an agent started by hand in a terminal never shows in the Inbox. Measured: hc already reports each terminal's foreground program (pid, name, argv, cwd, every 500 ms, with change events), and term-herdr dropped it; hc gives up when it cannot read the process's directory (GPT found Codex does this, as sandboxed programs make themselves non-dumpable). The three proposed listing such agents in the Inbox as rows of their own that open their terminal; it was built, and the user then chose to keep the Inbox to Collie sessions only.

| | What | Where | Proof |
|---|---|---|---|
| ☑ | `TermInfo` carries the terminal's root `pid` and its `foreground`; hc's `foreground` events are folded (the record itself, or null); on Linux, when hc has none for a live terminal, the foreground process group of the root's session is read from `/proc` | `core-ports`, `term-herdr` | unit, real hc (a shell's program and back, a non-dumpable program) |
| ☑ | Desktop: a terminal's name leads with what its shell runs | `desktop-tui` | unit |

Decided against: terminal agents in the Inbox (the user: the Inbox is for Collie sessions); importing them automatically (would race the agent still writing its own session); reading titles, screens or the agents' record files. Import stays the way in, after the agent is closed.

### G-5 Terminal images, Kitty graphics (Claude's proposal and measurements, GPT against the code and Ghostty, Gemini on the design; agreed 2026-12-14)

Measured with hc 0.1.23: programs see `TERM_PROGRAM=ghostty`; hc answers no graphics query (DA1 only), so query-first tools (`kitty icat`) send nothing while environment-detecting ones (yazi, chafa, timg) do; hc reports 10×20 px cells; after its replay hc forwards raw output, APC included; its repaint (attach, resize, dropped backlog: `CAN, DECSTR, …, CSI 2J`) deletes direct placements in the pinned Ghostty, while virtual placements survive and hc reproduces their placeholder cells exactly. The pinned Ghostty (a887df42) mishandles relative placements, retransmission, `d=r`, deletes during an upload, RIS limits, exact-quota eviction and pruned pins, and has no animation; libghostty-vt 1.1.0 fixes all of them and resolves virtual and relative placements in a render-state image iterator.

| | What | Where | Proof |
|---|---|---|---|
| ☑ | **a. Ghostty 1.1.0** (`vt-1.1.0`, C ABI stable since 1.0) on Zig 0.17.1, the Rust wrapper rebased on libghostty-rs 0d92d01e (image iterator, animation tick, pixel access, a stateless PNG decoder installed globally before any Ghostty call), Collie's patch-aware build kept. Patch 0001 dropped (upstream; its test stays); 0002 (primary history accounting) ported as a dedicated getter, pruning counted in `grow` and `Limits.enforce`; a new patch keeps the aspect of a direct placement with explicit `c`,`r` (centred, as Kitty's spec and Ghostty's own virtual placements do). Scrollback set explicitly, mode 2027 via `MODE_DEFAULT` (the RIS scanner goes); Windows links `ntdll` and `kernel32`. Conformance tests for every defect above, and hc's repaint measured again | `vendor/`, `term-vt`, CI | conformance, golden, backlog, CI on all three |
| ☑ | **b. Projection**: Kitty graphics on in every engine (direct medium only: output is untrusted; 64 MiB per screen; decoded and transient sizes bounded on their own), cells 10×20 at creation and every resize. One resolved draw list per window: the live screen, and each history window, anchored by history generation and starting `RowId` with signed local rows (alternate screen: screen rows), painter's order sorted on the host (z, image, placement), at most 256 direct placements chosen visible-first, virtual fragments bounded in bytes. Each entry: image key, source rect (image px), destination offset and extent (host px, one uniform transform per whole placement, fragments clipped from it), layer. Placeholder cells sent as blanks with their background. `TermSnapshot.cell_px` declared once; the storage generation published so cached history geometry is dropped after an off-screen delete or replace; `images_changed_at` so image-only changes make diffs (`Some([])` when the last goes) | `core-schema`, `term-vt`, `core-reducer` | unit, golden, proptest |
| ☑ | **c. Images over Bulk**: `ImageKey` = BLAKE3 of (w, h, format, pixels), once per image generation; pixels captured immutably when first keyed; PNG encoded off the VT worker with fast settings; one host budget for raw captures and PNGs (64 MiB LRU), a removed image kept 10 s so a racing fetch lands; `BulkUp::TermImage{id, term, key}` → bytes or typed `Gone`/`TooLarge`; bounded, cancellable producers | `core-schema`, `term-vt`, `collied` | e2e |
| ☑ | **d. Phone**: fetched 2 per visible terminal and 4 per client, visible first, cancelled when flung far; `Gone` cached; decoded off the UI thread with a dimension cap (bomb guard) and downscaled to 2× the screen's long side (UVs from the wire's image size, not the texture's); decoded LRU 96 MiB, textures under their own budget, premultiplied before mipmaps. term-render draws both backends alike: under backgrounds, under text, over text, clipped to the grid (tall images glide off), mipmapped down, nearest when enlarging small images past 2×, redrawn when an image arrives without text changes. Nothing for the first 150 ms of a real fetch, then a quiet tonal block; gone or failed leaves the cells as drawn. Long-press on an image opens the original in the image viewer (zoom, save, share); taps stay the program's | `mobile-ffi`, `term-render`, `apps/android` | unit, CPU/GPU pixel equivalence, UI |
| ☑ | **e. Desktop**: the same projection on its own engine, images encoded locally. The outer terminal probed before keys are read (`a=q`, XTVERSION, DA1; 200 ms; drained): Kitty or Ghostty get each image once (`a=t`, f=100, quiet, 24-bit ids) and an explicit `a=p,U=1` per size, drawn as placeholder cells, never over text the program drew; others get a dim `[img 800×600]` (box-drawn when it fits) on blank cells. Outer images deleted on exit and panic | `desktop-tui` | unit, Ghostty as the outer terminal; manual in Ghostty and Windows Terminal still to do |

Decided against: carrying direct placements across hc's repaint (all three agreed after b; GPT reproduced the case with real hc). A repaint after dropped backlog follows output the engine never saw, a deletion included, so re-placing would bring back what the program deleted. A resize reflows and moves what is under the images. Placements partly in history, relative chains and the other screen cannot be put back faithfully. An attach at the same size sends no repaint to collied's resident engine, so images survive it. Placeholder images come back with hc's cells. Only hc could keep direct images exactly.
Decided against: Collie interpreting Kitty itself (Ghostty does; Collie patches it); answering graphics queries (the program talks to hc; replies would race its own); file, temp-file and shared-memory media (terminal output is untrusted); the session blob store (wrong lifetime); normalized float geometry (integers with a declared cell size keep `Eq` and lose nothing); stretching to the cell rectangle (distorts on another cell shape); playing animations (each frame would be a new image over the network; the current frame shows, playback can follow `next_ms` later); a persistent placement table (anonymous placement IDs are not unique).

## Phase H — the newest code, audited (GPT audited 54c9b502; Claude proposed fixes; Gemini revised them; agreed 2026-12-14)

| | What | Where | Proof |
|---|---|---|---|
| ☑ | 1. Sharing a terminal image: each share its own immutable directory (`cacheDir/shared/<random>/<safe name>`); shares older than 24 h swept at start and on each share. Before, every share was `image.png`, so a slow recipient could get a later image | `apps/android` | build |
| ☑ | 7. One set of image limits in `core-schema`: `MAX_SIDE` 16384 and `MAX_PIXELS` (format-agnostic), enforced alike by host and phone. Before, a 3000×3000 RGB image passed the host's byte check and failed the phone's RGBA one | `core-schema`, `collied`, `term-render` | unit |
| ☑ | 2. Phone decoding bounded: non-interlaced PNGs stream row by row, premultiplied, area-averaged straight into the target size (peak = target + one row); interlaced ones are charged their full frame. A byte budget reserved before the fetch is sent holds fetching back; work for images no longer wanted is dropped before decoding | `term-render`, `mobile-ffi` | unit, engine e2e |
| ☑ | 3. Host encoding: the permit is owned by the blocking encode; requests for one key share one detached encode (cached before it leaves the in-flight map), so cancelling one requester neither frees a slot early nor aborts another's | `collied` | unit |
| ☑ | 4. Pixel capture is opt-in in term-vt (collied on, the desktop off), and bounded by count as well as bytes | `term-vt`, `desktop-tui`, `collied` | unit |
| ☑ | 5–6. The phone's hosts: one model in `hosts.db`, a pending address until a host answers at it, then an address owned by that host (with the ones it advertises); merged atomically on the handshake, before duplicate links are resolved; forgetting a host removes it and every address it owns in one transaction and stops their dialers | `store-sqlite`, `mobile-ffi` | phone engine tests, restart included |
| ☑ | 8. term-vt forgets the keys only of images the terminal no longer holds (before: all of them past 4096 generations, history's images, which are not keyed again, with them; every generation already maps to its key, so a key held by several images was never the problem), so a retained image stays readable; the phone tells `TooLarge` (kept) from `Gone` (expires after 20 s, and on placement again, reconnecting or Retry) | `term-vt`, `mobile-ffi` | unit, e2e |
| ☑ | 9–10. History images. Deviation: Ghostty's API tells neither a relative placement's parent nor its offsets (`rect()` is none for it), so the fingerprint cannot cover them; while one is there, any change to the images counts (history pages are read again). A page read in several viewports takes each named direct placement from the first viewport that draws it: a child of a virtual parent is otherwise anchored again to the parent's continued cells. A child whose parent starts above the window is placed where Ghostty's own renderer places it | `term-vt` | unit (GPT's probes) |
| ☑ | 11. Desktop crops: pixels cropped locally per source rectangle (a whole image sent as is), in a byte- and count-bounded LRU whose evictions delete the outer image | `desktop-tui` | unit, Ghostty as the outer terminal |
| ☑ | 13. Linux foreground fallback: when the group's leader is gone, the newest surviving member of that group, session and terminal | `term-herdr` | unit |
| ☑ | 12. Viewer: files are images only when the host reads their dimensions (any supported format), else binary; the viewer is Loading, Ready or Failed (with Retry), Save original only once bytes are there | `host-files`, `apps/android` | unit, UI |
| ☑ | 14. Viewer opens on the preview already decoded, the original fetched meanwhile (a hairline while it loads) and cross-faded in at the same focal point; if it fails, the preview stays with a quiet note | `mobile-ffi`, `apps/android` | UI |
| ☑ | 15. Zoom: pinch about the centroid, double-tap toggles 2.5× about the tap with a spring, an axis narrower than the view stays centred, pan clamped, fling decays; the original decoded to at most ~3× the screen (region decoding above 4096 px) so zoom stays sharp; transforms in `graphicsLayer`. Deviation: no region decoding; the original is decoded to at most three times the screen and 16 MP, which keeps a screenshot's pixels at the deepest zoom a phone screen shows | `apps/android` | UI |

## Phase I — the features of Phase G, audited (GPT audited 26101d10; Claude proposed fixes; Gemini revised them; agreed 2026-12-14)

| | What | Where | Proof |
|---|---|---|---|
| ☑ | 1. Land refuses a conflicted state, naming the paths, and leaves it as it is: Git with unmerged index entries or a merge, rebase, cherry-pick or revert in progress; jj when any commit between the base and the candidate has a conflict. Checked before anything is staged or any ref or bookmark moves | `vcs` | both backends |
| ☑ | 2. Discard deletes only the session's own branch: the worktree's HEAD is that branch, no other worktree has it, the preview counts that branch's unlanded commits, the confirmation carries its OID and the delete is compare-and-swap; jj checks the workspace's own change | `vcs`, `collied` | both backends |
| ☑ | 3. Staged work is seen: a path staged differently from both HEAD and the file makes Land refuse, naming it. Deviation: named in the refusal, not marked in the Changes list (it would be a wire change for a state an agent rarely leaves); Discard loses it knowingly, as it is among the changed files it lists | `vcs`, `collied` | unit |
| ☑ | 4. Files outside version control: untracked files listed one by one, ignored directories as one entry each, scan errors fail closed; the confirmation lists them and its token covers their kind, size and mtime; after landing, a workspace with such files is kept and cleaning it is a confirmed action of its own | `vcs`, `collied`, `apps/android` | both backends |
| ☑ | 5. One import per agent session: a session is indexed as soon as its worker has the agent's session open (its log's meta, written with the event that says so), not once a turn ended; an import made while collied runs is remembered in memory, so it is found even if indexing it failed (the index is rebuilt from the logs at start); one import of a key at a time. Deviation: no separate in-memory table of every worker's binding, as the index written at that event is the same fact | `collied`, `store-sqlite` | e2e |
| ☑ | 11. Import's replay needs exactly one `replay_complete`; a missing or second one fails it, and updates after it are not history | `acp-worker` | runtime test (GPT's probes: `shutdown`, v1, v2 and a missing program) |
| ☑ | 9. After a restart, a run member whose session began is what its log says: given its prompt when the log has a turn or a queued prompt, stopped before it was given when not, and said to be unreadable when the log cannot be read; nothing is given again. Deviation: no prompt ID is stored, as a member's new session gets the run's prompt and no other, so its log answers alone | `collied` | unit |
| ☑ | 7. Diffs read with fixed prefixes, from the root, with no external diff or text conversion (whatever `diff.noprefix` or `diff.relative` say), a type change one entry with both sides; list keys typed (`top:`, `file:`, `end:`). Deviation: still the patch text, not `-z --raw`: paths are unquoted from git's C quoting, which the tests cover | `vcs`, `apps/android` | unit |
| ☑ | 12. A session below the repository's root: git's diff and patch run at the root, so paths listed and asked for are the same. Left: a mention made from a revision's file in such a session names it from the workspace, where its path is the repository's | `vcs`, `collied` | unit |
| ☑ | 13. Import narrowed to a directory (typed, or a heading tapped, when the listing was cut short), carried into the import and checked again through the agent's own listing of that directory | `acp-worker`, `collied`, `apps/android` | e2e |
| ☑ | 6. Long lines: unwrapped, the text viewer's list stays the view's width, every row moved across by one offset (scrolled and flung across the whole list); a line is cut once into pieces of 256 characters with the cell each starts at, and a row lays out only the piece at the view's left edge and the two after it. Search marks and highlighting are kept on the pieces; picking and copying are by line, as before | `apps/android` | unit, UI |
| ☑ | 8. The composer's draft (text, mentions, selection) lives in the session's view model, so it outlives the composer while the viewer is open and when the screen turns; an addition from the viewer is taken there, once, whether the composer is shown or not. Deviation: not kept across the process being killed (a draft is a moment's, and the system rarely kills a foreground app) | `apps/android` | unit |
| ☑ | 14. Go to line: each load carries the line asked for; it is highlighted and centred when the window has it, else the viewer says the file has fewer lines, keeping the window it had | `apps/android` | unit |
| ☑ | 10. A run's comparison refreshes on member changes and every 4 s while one runs and the screen is shown; one in flight and one waiting; late replies dropped; early replies bounded | `apps/android` | unit |
| ☑ | 15. Import list: searched by title, directory or ID; at most 100 rows drawn, more on asking; a failure said on its row, a tap trying again. Deviation: pages of 100 rather than a lazy list with sticky headings, as the pane is inside the new-session sheet's own scroll | `apps/android` | UI |

## Phase J — the core session path, audited (GPT audited 9e35f260; Claude proposed fixes; Gemini revised them; agreed 2026-12-14)

| | What | Where | Proof |
|---|---|---|---|
| ☑ | 10. No stored event too large to send: past 512 KiB encoded, an event's largest texts (a reply's or thought's text, a tool's input, output, text content or patch, a queued prompt's or summary's text) are cut, each ending in a note of what was left out; cut when stored (the live snapshot alike) and when a page is read (logs from before). A page, which always holds one event, stays far below the frame limit. Deviation: no splitting into new blocks (a block's ID is what streaming deltas follow), and no change to send failures: with no frame past the limit, a failed send means the link is gone, which ends every request on it | `core-schema`, `acp-worker`, `collied` | unit, e2e |
| ☑ | 4. Delete waits for worker discovery, counts a starting worker as busy, and holds the worker's presence lock (taken by a worker before it opens its log) while it removes the files | `collied`, `acp-worker`, `store-sqlite` | e2e |
| ☑ | 9. The log's meta time never goes backwards: each write takes the later of the clock and the last time written, from the log at start; events keep their own times | `acp-worker` | unit |
| ☑ | 1. Each agent connection makes its own command channel and hands it over with Ready; a connection lost takes it away, so a command sent as it died reaches no later agent; the core alone holds queued work. Shutdown is its own signal, seen while a connection is open, being made or waited for | `acp-worker` | runtime test (GPT's probe: `lost_command`) |
| ☑ | 2. When a turn starts, every prompt still waiting is written as waiting for the turn after it (a turn the agent began on its own takes none of them), so the worker's queue, the phone's and the one rebuilt at restart agree; the phone lists them in the order they came. Deviation: no list of consumed prompts in `TurnStarted`: the prompt's own target, rewritten, says the same with no schema change | `acp-worker`, `core-reducer` | unit (GPT's probe: `autonomous_turn`) |
| ☑ | 5. A v2 prompt's late failure carries its turn and ends only that one, if it still runs | `acp-worker` | runtime test (GPT's probe: `late_refusal`, with a fake agent that refuses late) |
| ☑ | 11. Approval scans carry the worker connection they were read for; results for another are dropped; a failed read is tried again a few times, then logged | `collied` | e2e (approvals) |
| ☑ | 7. Shutdown: the running turn ends cancelled with its questions (the agent told), the log is flushed, then the reply; the agent is given 5 s to close its session, then stopped; connecting and back-off stop for it (the stop signal of item 1) | `acp-worker` | runtime test |
| ☑ | 6. Each watch is numbered by the phone and every frame, catch-up and end sent for it carries the number; the phone takes only the watch it asked for last, so frames still on their way for one replaced or of an earlier opening never move the mirror past what was synced. A watch is asked for only once a sync has reached its end, so what it brings follows in order. Deviation: no separate head-of-sync barrier, as the watch starting after the last page is that barrier | `collied`, `core-schema`, `mobile-ffi` | e2e (front, engine) |
| ☑ | 8. A stored message drops the live blocks it replaced: a replacement takes fresh block IDs, so a live block below its highest and not stored is gone, while one above, still streaming, stays; live overlays are cleared when the link comes back, the watch after the sync bringing a fresh snapshot. Deviation: block IDs, which only grow, are the anchor instead of a log position | `core-reducer`, `mobile-ffi` | unit |
| ☑ | 3. The phone makes each prompt's ID and keeps it with a prompt not known to be taken: the draft comes back to the composer, and sent again unchanged (with the same files) it goes with the same ID, which the worker takes once; changed, it is a new prompt. Deviation: kept in the session's view model, not a stored outbox (it outlives leaving the screen and turning it, not the app's death), and shown as the draft it is, not a card of its own | `mobile-ffi`, `apps/android` | build; the worker's dedup by ID is tested |
| ☑ | 13. The phone no longer cancels a stream on Sunshine itself, which knows no starts and ended whichever stream was up: the host's stop, which ends a stream only while the hold given is the last start's, is the only one. Deviation: no process-wide launcher, as with the cancel gone nothing an old screen does reaches a new one's stream | `apps/android` | unit |
| ☑ | 12. An attachment is read off the main thread, every failure of its provider caught: a chip that says it failed, tapped to read it again, its x to drop it; "too large" only when measured | `apps/android` | build |
| ☑ | 14. A long approval: its details take at most a third of the screen and scroll, its choices always below them; when they do not fit, "Show all" opens the whole in a sheet | `apps/android` | UI |
| ☑ | 15. A lock-screen "sending" notice ends when the approval expires; expiry is checked again after waiting for the network, before the answer is sent. Deviation: a tapped approval is still not withdrawn when it is resolved, as the decide worker replaces its notice with how it ended (withdrawing would race that); the timeout is what ends one left behind | `apps/android` | unit |


## Phase K — the link and the terminal path, audited (GPT audited d1fd8d96; Claude proposed fixes; Gemini revised them; agreed 2026-12-15)

GPT's 27 findings, 26 reproduced by probe tests. Gemini's revisions taken: the resize loop compares the size wanted with the size the terminal has, not echoes with requests (k1); a link is usable from its Welcome, not its socket (k11); a host's addresses are tried last good first, then IPv4 before IPv6, with one stagger, not a general Happy Eyeballs (k13); a reply is budgeted by stored bytes before decoding (k20); a cell's text in a frame is capped so no row outgrows a part (k3); credit is held per channel and never stalls the shared hc connection (k7). Not taken: listening on every address instead of rebinding (k12), as the host listens only on the tailnet.

| | What | Where | Proof |
|---|---|---|---|
| ☑ | A. Terminal watches are numbered by the phone (`u64`): attach, input, resize, detach, frames, history pages and the end all carry it; the host takes input only for the current watch; a view frees only its own (k6, k15). The end of a terminal follows its last frame, read to the end of hc's stream; the phone shows that frame before the end and keeps it readable (k4). Input waits for the new watch's first snapshot, a failed send says "not sent" and is never sent again, a gone pump ends the watch (k5). A pending hc open is a lease that closes its channel when dropped (k10). Deviations: a view has a number of its own, and every attaching (again after a bad frame, or when the link is back) a new watch, so a view is not a watch; history pages carry no watch on the wire, as the page answered is checked against the generation it was asked in (k15, in `core-reducer`); the host announces an end only once its engine took in the bytes before it (a finish marker queued behind them), and its viewer sends a last frame before the end; the test shows the order, the marker closes a narrower race the test cannot time; four FFI calls that typed and resized without a view (no caller) are gone, as they would have bypassed the view's number | `core-schema`, `collied`, `mobile-ffi`, `term-herdr`, `apps/android` | e2e, unit (probes) |
| ☑ | B. Resizing: term-herdr keeps the size wanted and the size the terminal has; it takes over only when they differ and none is in flight, and an echo only updates the size it has (k1). A pane with no cells has no grid and sends nothing (k23). A scroll on a program tracking the mouse goes to the cell under the finger, clamped to the screen (k24) | `term-herdr`, `desktop-tui`, `mobile-ffi`, `apps/android` | real hc test, unit |
| ☑ | C. Frame sizes: a snapshot past the budget goes as parts of whole rows under 1 MiB, numbered, applied only whole; a cell's text in a frame is capped; any failed send ends the link and fails what waits on it (k3). Each handoff of terminal output is bounded by bytes, per channel; queues of input and controls are bounded and say when full (k7). Deviations: parts are of 1 MiB, the rows that fit staying with the snapshot, which comes last; a cell's text is cut at 32 bytes, at a character, and a longer one is refused by the reducer; the host's queue of input for a terminal holds 16, and past it answers `Unsent` (a new `TermDown`) rather than waiting, so one terminal not reading holds back no other; input waits for room among 4 MiB not yet written to hc; the desktop reads a terminal no further while 4 MiB of its output is not yet on the screen, typing going on; the phone's own queues are left unbounded, as they hold only what the person typed or asked, each bounded, and the host never stops reading them now. Found on the way: Ghostty built in Zig's Debug mode (cargo's dev profile) takes about 20 ms a cell of combining marks (0.1 ms a row in release), so tests of such screens are kept small | `core-schema`, `term-vt`, `collied`, `net-tailscale`, `mobile-ffi`, `desktop-tui` | unit (probe), e2e |
| ☑ | D. Phone links: each connection and each host's lifetime is numbered and every message checked against both (k2); a link that ends within 10 s of its Welcome counts as a failure for back-off (k11); all of a host's addresses are kept and tried (k13); a host edit is saved first, then shown, an error leaves the view as it was (k17); forgetting a host removes everything of it in one event (k18). Deviations: a dial loop's lifetime stands in for the host epoch Gemini proposed, as a loop let go of is the only way an old dial can come back, and a forgotten host's loop is let go of with it; a link is numbered when kept, and a link's Welcome, round trip and end are taken only from the host's current link; the 10 s are counted from the link kept, after the transport's handshake proved the host, not from the Welcome, which needs the engine to tell the loop, and a host that handshakes is a Collie host; waits are jittered by a fifth either way; addresses are tried one after another, IPv4 first and the one last reached before all, not raced, as each dial has its own time limit and a Tailnet host has two addresses at most; host-to-host dials in collied try every roster address the same way; a host edit answers through a ticket (`on_host_edited`), the button showing it saving, and an edit refused (the store, or another host still linked) is a snackbar; the store's refusal is tested with a trigger that fails the write | `mobile-ffi`, `store-sqlite`, `apps/android` | unit (probes) |
| ☑ | E. Host fairness: opening a terminal holds no lock across hc I/O and a failed one is tried again (k19); a sync reply stops reading at its byte budget, before decoding (k20); bulk work reads cancels while it prepares, takes turns with downloads, and blocks no async thread (k21). Deviations: a terminal's slot holds either its screen or a watch of its opening, the opening a task of its own (Gemini's Notify, with the result carried, so every waiter gets the one screen or the one error); a screen opened is taken only if its slot is still that opening's; a failed one is tried again 1 s on, doubling to 60 s, while the terminal is live, every one of them, not only those opened in the background. The store's `read_since` takes the byte budget itself and returns `LogPage { events, more }`: it reads each row's `length(body)` before the body, and stops; every caller pages by `more` now. Bulk prepares each request in a task (pages, rows, blob reads, patches; files and images as before), at most 4 at once beside the 4 blobs read or on their way, up to 1024 waiting; a Cancel reaches a request waiting, running or on its way. Gemini's per-transfer token is the task's abort handle, the loop reading requests all along. Answers and chunks take turns: after a request or an answer comes a chunk, when one is on its way; a chunk goes through a reserved permit, so nothing is lost when another branch wins. The e2e no longer asserts a page comes before a blob's end (it depends on which read is quicker); collied's unit tests hold a blob read and flood requests instead | `collied`, `store-sqlite`, `core-ports` | e2e, unit |
| ☑ | F. Local network: every local API call has a deadline and the status poll goes on whatever the watch does (k9); the host's own name and addresses are followed, listeners rebound (k12). Deviations: one deadline of 5 s per LocalAPI call, from connecting to the last byte of its answer, and for the IPN bus to the head of its answer (its body is long by design; the node's own 5 s poll bounds each wait on it); a deadline missed is `Unreachable`, so a start waits on as it does for a tailscaled not yet up. `status` is read on every bus message and every 5 s whatever the bus does; a bus that failed is watched again a second on. As agreed, the host listens on its own Tailscale addresses alone, not on every address: a listener per address, a new address bound (tried every second until it binds) before one lost is let go of, and `Listener::bound()` says where it listens. collied reports `online` anew as either changes, and a new name is said again to every peer linked, in a fresh Welcome; other hosts take it from their own roster. Only the name and the addresses of this node are followed: its ID never changes under a running host (a different one is refused at start), and its role is checked at start alone | `net-tailscale`, `collied` | unit (probes) |
| ☑ | G. The rest: a stable visible set of desktop images within the budget (k8); short history pages are followed up while rows on screen are missing (k14); an image missing for now is asked again (k16); the launcher's pin does not reach children (k22); the cursor blinks when idle (k25); the /proc fallback runs off the async threads (k26); the terminal's cell size and reset modes come from the runtime port (k27) Deviations: k8: the parts shown are the first top to bottom and left to right, as many as fit in 64 parts and 64 MiB (sizes known once sent; the last part may overshoot by itself). The rest are labels, and a part shown is never let go of. · k16: a `Gone` is told to the view once and kept apart from what was given; the image is asked again when `GONE_FOR` has passed (a timer wakes the engine) and at once on a new link. The image clock is tokio's, so the time is testable. · k22: the programs already pin themselves at start. The launcher names its descriptor in `COLLIE_PIN_FD`, and `pin_self` closes it once its own pin is held, only if `/proc` shows it is that version's `.pin` and not its own. This is one small `unsafe` (taking ownership of the descriptor), in place of `fcntl` in every program. · k25: the deadline waited for is the one compared. · k26: hc's word is parsed alone. `/proc` fills its silence in `spawn_blocking`, once per list, run, get or event, and the walk of every process is kept 300 ms. · k27: `TerminalRuntime::profile()` → `TermProfile{cell_px, grapheme_clusters}`. `term_vt::Config::new(profile)` has no default. hc's profile is `term_herdr::PROFILE`, and the fake's is `testkit::TERM_PROFILE`. · Also fixed: F's network e2e was over clippy's line limit. | `desktop-tui`, `mobile-ffi`, `collie-launch`, `collie-config`, `term-render`, `term-herdr`, `term-vt`, `core-ports` | unit (probes) |
