# Baya Wire Protocol

Baya uses [Agent Client Protocol](https://agentclientprotocol.com) (ACP v1)
between the phone and the Host:

```text
phone (ACP client) ⇄ Baya host (ACP agent to the phone) ⇄ herdr terminals and records
```

To the phone, a computer is one ACP agent whose sessions represent the
supported desktop agents in herdr. The host reads their transcript and fans updates and permission questions out
to every phone that has the session open. Baya's own features (pairing,
folders, files, live session list) are `_baya/*` extension methods and
`_meta.baya` fields, as ACP prescribes for extensions.

## Agents

Conversations run in [herdr](https://github.com/herdrdev/herdr-core) panes on
the computer: each agent runs in its own TUI (`claude`, `codex`, `pi`, `dsh`,
`agy`), while Baya watches the agent's on-disk conversation record and mirrors
it to phones as ACP `session/update` notifications. What the phone sends is
typed into the pane so the phone chat and desktop terminal stay two views of
the same conversation.

The sources are layered, best first: a structured live channel (Codex's
app-server today) over the agent's ACP or hook protocol over its on-disk
record over its screen. `_meta.baya.syncLevel` says which one is carrying a
session (`live`, `mirror` or `terminal`); record parsing is the fallback that
makes agents without an API work, not the design centre. Each agent's
capabilities live in `host/src/herdr/adapters.ts`.

Agents are configured per computer (`config.json`):

```sh
baya agents add claude --name "Claude Code" -- CLAUDE_CODE_EXECUTABLE=/path/to/claude claude-agent-acp
baya agents add codex --name Codex -- CODEX_PATH=/path/to/codex codex-acp
baya agents add deepseek --name DeepSeek -- dsh --profile acp
```

Leading `NAME=value` words are stored as the agent's environment. Short-lived
ACP agent processes are also spawned on demand for agent-level queries
(`_baya/computer_sessions`, `_baya/agent_sessions`, and model/command
discovery).

## Reaching the host

The host listens on loopback for `tailscale serve`, which publishes it at
`https://<computer>.<tailnet>.ts.net/baya-pair/<label>`, where the label is
`windows`, `wsl`, `linux` or `macos`, so two hosts can share one computer.
The same listener binds all interfaces for the LAN/tunnel direct endpoint and
the preview proxy; `/info` and `/pair` themselves answer only loopback
callers. Under that path:

- `GET …/info` → `{"label","name","key"}`, the host's public key, to a
  caller whose `Tailscale-User-Login` is the computer's own account;
- `POST …/pair` → a pairing URI, to the same caller **and only while a local
  pairing window is open**: `baya pair` on the computer opens one for ten
  minutes. Without a window the answer is `503` and no token is minted, so a
  local process cannot talk its way in by spoofing the loopback header;
- `…/direct` is the phone's WebSocket.

Responses carry `Cache-Control: no-store`.

## Transport

Two transports carry the same Noise session:

- **WebSocket**, through `tailscale serve`, a LAN address or the tunnel: one
  Noise message per binary frame, with the three-lane priority queue
  (`urgent` control before `normal` RPC before `bulk` file data).
- **BayaQUIC v2** (UDP, on the pairing port + 1): a 16-byte authenticated
  header as AEAD associated data, one ChaCha20-Poly1305 packet per datagram,
  an RFC 6479 2048-packet sliding-window anti-replay filter, per-stream
  sequence numbers with bounded out-of-order buffers (512 chunks/stream,
  4 MiB total), 3 ms delayed batched ACKs (up to 180 entries/packet, instant
  flush on Stream 0 or >= 16 entries), independent 100+ streams for
  terminals/files, a 512 KiB send window, RFC 9000 `PATH_CHALLENGE` (`0x08`) /
  `PATH_RESPONSE` (`0x09`) path validation before committing connection
  migration, and RFC 5389 STUN + `_baya/p2p_punch` (`0x0A`) simultaneous UDP
  NAT hole punching for VPN-free cross-network P2P. It is Baya's own
  reliable-UDP protocol, not IETF QUIC: no TLS layer (Noise already provides
  the keys), with an AIMD congestion window, monotonic token-bucket pacer
  (2 ms LAN RTT floor), and 3-ACK fast retransmit.

Inside the WebSocket transport the first plaintext byte of a frame is a flag:

| Flag | Meaning |
|---|---|
| `0` / `1` | uncompressed JSON piece, more / last |
| `3` / `4` | deflateRaw JSON piece, more / last |
| `2` / `5` | data frame, uncompressed / deflateRaw: `[flag][stream u32 BE][offset u64 BE][bytes]` |

Compression is offered by the phone (`"compress":"deflate"`) and accepted in
the handshake reply; JSON is compressed from 1 KiB and data from 512 B. The
phone picks the stream ids. Each side sends a message's pieces back to back,
so a data frame falls between messages, never inside one.

## Security

Each computer has one long-lived Ed25519 identity, stored in the operating
system keyring (or a protected file on headless machines). Each phone has its
own Ed25519 owner identity. For Noise both are used as X25519 keys (the
private scalar per RFC 8032 §5.1.5, the public key by the birational map).

### Noise

The handshake is [Noise](https://noiseprotocol.org/noise.html) IK with a
hybrid post-quantum key exchange appended before the keys are split:

```text
Noise_IK_25519_ChaChaPoly_SHA256, prologue "baya/1"
  <- s                          the phone knows the computer's key from pairing
  -> e, es, s, ss               payload {"ed25519", "pqEk"}
  <- e, ee, se                  payload {"compress","priorityMux","pqSuite","pqCt"}
  mixKey(ML-KEM-768(pqEk, pqCt)) before split()
```

`pqEk` is a fresh ML-KEM-768 encapsulation key generated per connection (so
the post-quantum half also has forward secrecy); the computer encapsulates to
it and returns the ciphertext as `pqCt` inside the authenticated second
payload. Both sides mix the resulting 32-byte secret into the chaining key
before `split()`, so a future quantum attacker needs both X25519 and
ML-KEM-768. A phone that sends no `pqEk` gets plain IK; the handshake is
authenticated, so a network attacker cannot force that downgrade.

This hybrid combiner is Baya's own construction, not a published Noise
pattern: it is documented here and pinned by Baya's cross-language handshake
vectors (`.orchestration/contracts/noise_baya_vector.json` and
`.orchestration/contracts/noise_ikpq_vector.json`, verifying byte-for-byte
Node 26 OpenSSL `node:crypto` ↔ pure-Dart FIPS 203 ML-KEM-768 interop and
implicit rejection).

One round trip authenticates both sides, and the ephemeral keys give forward
secrecy: a stolen identity key cannot decrypt recorded traffic. The computer
checks that the phone's claimed Ed25519 key maps to the static key the
handshake proved, and uses it as the phone's identity.

The nonce counters reject any replayed, reordered, dropped or forged frame;
the computer then closes the connection (`4002`). Nothing in between,
`tailscale serve` included, can read or change a byte.

Both implementations are pinned to the cacophony IK vector
(`.orchestration/contracts/noise_ik_vector.json`) and to a Baya handshake
vector (`noise_baya_vector.json`, from `host/test/make-noise-vector.ts`).

The host closes the socket with `4003 unpaired` when the phone's pairing is
revoked (`baya unpair`), at once.

## Pairing

`baya pair` issues a random single-use token, valid for up to ten minutes;
while that window is open, `POST …/pair` returns the same URI, so a phone
that can only type the computer's name can pair without scanning:

```text
baya://pair?t=<token>&epk=<computer key>&n=<computer name>&e=<…/direct address>
```

The phone connects (the handshake proves its key) and calls:

```json
{"jsonrpc":"2.0","id":1,"method":"_baya/pair","params":{"token":"…","deviceName":"Pixel"}}
→ {"jsonrpc":"2.0","id":1,"result":{"hostname":"studio"}}
```

Failures are JSON-RPC error `-32000` with `data.reason` `token_expired`,
`token_consumed` or `token_unknown`. Until a key is paired, `_baya/pair` is the
only method it may call; anything else fails with `-32000` and
`data.reason: "unpaired"`.

## Phone → host

The phone sends `initialize` (protocol version 1), with
`_meta.baya.device` naming the phone (its name in Settings, else maker and
model); the host records it, with the time, for `baya devices`. The answer
describes the computer and its agents:

```json
{
  "protocolVersion": 1,
  "agentInfo": {"name": "baya", "title": "Baya", "version": "<host version>"},
  "agentCapabilities": {
    "loadSession": true,
    "promptCapabilities": {"image": true, "audio": false, "embeddedContext": false},
    "sessionCapabilities": {"list": {}, "close": {}, "delete": {}}
  },
  "authMethods": [],
  "_meta": {"baya": {"hostname": "studio", "screen": true, "endpoints": ["quic://100.64.0.2:7481", "https://studio.tail1234.ts.net/baya-pair/windows/direct"], "agents": [{"id": "claude", "name": "Claude Code", "available": true}]}}
}
```

Standard ACP methods, with Baya's meaning:

| Method | |
|---|---|
| `session/list` | Every active pane session on the computer, newest first by `updatedAt`. `_meta.baya.workspaces` lists herdr workspace names, including empty workspaces. |
| `session/new` | `{cwd, _meta.baya.agent, _meta.baya.space?, _meta.baya.agentSessionId?}`; starts an agent in a herdr pane (or adopts an existing conversation by validated `agentSessionId`) and attaches this phone. |
| `session/load` | With `_meta.baya.resume: {epoch, seq}` from an earlier `cursor`, sends only the updates the phone missed and answers `_meta.baya.resumed: true`; otherwise replays up to the last 800 transcript updates. Either way it sends current `usage_update`, `queue_update`, `available_commands_update`, and answers with `configOptions`, `modes`, `cursor: {epoch, seq}` and `_meta.baya`. |
| `session/prompt` | Sends text, image file paths (stored under `$BAYA_HOME/tmp/images`), or `resource_link` paths into the pane. A retry uses the original `_meta.baya.messageId` and `promptEpoch` from the session setup. Receipts are scoped to the phone and live pane instance. |
| `session/cancel` | Sends Escape / interrupt to the pane and cancels the active turn. |
| `session/set_config_option`, `session/set_mode` | Sends the corresponding slash command to the agent's pane and broadcasts updated config options. |
| `session/close` | Detaches this phone from the session's live updates. |
| `session/delete` | Closes the agent's pane and removes the session. |

Baya methods:

| Method | Params | Result |
|---|---|---|
| `_baya/browse` | `{path?, showHidden?}` | `{path, parent, home, roots, directories:[{name,path}], truncated}` |
| `_baya/files` | `{sessionId, path?, showHidden?}` | `{root, path, parent, entries:[{name,path,type,size,modifiedAt}], truncated}` |
| `_baya/read_file` | `{sessionId, path}` | `{name, path, size, modifiedAt, content, binary, truncated}` (256 KiB at most) |
| `_baya/upload_begin` | `{sessionId, name, size, dir?, stream}` | `{uploadId, dir}`: starts sending a phone file (100 MB at most) into `dir`, a folder inside the session, or `.baya/uploads` there (kept out of git, symlinks refused). The phone then sends its bytes as data frames of `stream`, in order |
| `_baya/upload_resume` | `{uploadId, stream}` | `{received}`: after a dropped connection, the phone's data frames continue on `stream` from `received`. An upload waits 30 minutes for its phone to come back |
| `_baya/upload_finish` | `{uploadId}` | `{name, path, size}` once every byte arrived; the name is made safe and `name (2).ext`… if taken |
| `_baya/upload_cancel` | `{uploadId}` | `{}`; drops the partial file |
| `_baya/download_open` | `{sessionId, path, offset, stream}` | `{name, size}`: a session file (100 MB at most) streams as data frames of `stream` from `offset` (where a resumed download carries on), then `_baya/stream_end` |
| `_baya/stream_close` | `{stream}` | `{}`; stops a download |
| `_baya/archive_list` | `{sessionId, path}` | `{entries:[{name,size,directory}], truncated}`: a zip (also jar, apk, whl, epub…), tar or tar.gz in the session |
| `_baya/archive_extract` | `{sessionId, path, entry}` | `{path, name, size}`: the entry written below the session's `.baya/extracted`, names made safe |
| `_baya/convert_pdf` | `{sessionId, path}` | `{path, name}`: an office document (doc/x, xls/x, ppt/x, odt/ods/odp, rtf) as PDF in `.baya/converted`, through LibreOffice. Error reason `no_office` when the computer has none |
| `_baya/adb_status` | `{}` | `{adb, devices:[{serial,state}], tools}`: the computer's `adb` (null without one), `adb devices`, and whether the phone tools are installed |
| `_baya/adb_pair` | `{address, code}` | `{output}`: `adb pair` with the phone's Wireless debugging pairing address and six-digit code |
| `_baya/adb_connect` | `{address}` | `{serial, output}`: `adb connect`; fails unless the phone then shows as `device` |
| `_baya/adb_disconnect` | `{address}` | `{output}` |
| `_baya/agent_sessions` | `{agent, cwd}` | `{sessions}`: the agent's `session/list` in that folder, without those Baya already has |
| `_baya/computer_sessions` | `{}` | `{sessions, failed}`: recent conversations across all available ACP agents on the computer |
| `_baya/session_to_window` | `{sessionId}` | `{sessionId}`: moves a herdr TUI session into the herdr-app window (herdr-core) |
| `_baya/pane_screen` | `{sessionId}` | `{text, rows}`: visible screen snapshot of the session's pane |
| `_baya/pane_input` | `{sessionId, keys?, text?}` | `{}`: sends keys or text straight to the session's pane |
| `_baya/question_answer` | `{id, answer}` | `{}`: answers a queued Claude Code hook question (permission / AskUserQuestion) |
| `_baya/terminal_list` | `{}` | `{available, terminals}`: live herdr-core terminals on the computer |
| `_baya/terminal_run` | `{cwd?, command?, args?, cols?, rows?, agent?}` | `{address}`: starts a new herdr-core terminal |
| `_baya/terminal_session` | `{sessionId}` | `{available, terminal?, observe?}` or `{available, pane: true}`: the herdr-core terminal backing a session, if it has one |
| `_baya/terminal_attach` | `{terminal, stream, cols?, rows?}` | `{terminal}`: attaches live binary output of `terminal` onto data frame `stream`; its size arrives as `_baya/terminal_size` |
| `_baya/terminal_detach` | `{stream}` | `{}`: stops streaming terminal output |
| `_baya/terminal_read` | `{terminal, lines?}` | `{text}`: reads scrollback history from `terminal` |
| `_baya/terminal_close` | `{terminal}` | `{}`: kills and removes a herdr-core terminal |
| `_baya/terminal_input` / `_baya/terminal_resize` | `{stream, data}` / `{stream, cols, rows}` | Notification (no reply): writes stdin bytes or resizes an attached terminal |
| `_baya/screen_info` | `{}` | `{ready, address?, reason?}`: Sunshine remote-control readiness on Windows |
| `_baya/screen_install` | `{}` | `{}`: installs Sunshine on Windows |
| `_baya/screen_pair` | `{pin, name}` | `{}`: completes Moonlight PIN pairing against local Sunshine |
| `_baya/git_status` | `{sessionId}` | `{root, branch, upstream, ahead, behind, files:[{path,status,added,removed}]}` for the session's repository |
| `_baya/git_diff` | `{sessionId, path}` | `{path, untracked, hunks:[{header,oldStart,newStart,lines:[{kind,text}]}]}`, against `HEAD` |
| `_baya/git_revert` | `{sessionId, path, hunk?}` | Undoes one hunk in the working tree, or the whole file (a new file is deleted) |
| `_baya/git_commit` | `{sessionId, message}` | `{commit}`: commits every change |
| `_baya/git_push` | `{sessionId}` | `{}`; sets the upstream on the first push |
| `_baya/pr_create` | `{sessionId, title, body?}` | `{url}`, through the GitHub CLI on the computer |
| `_baya/worktree_create` | `{cwd, name}` | `{root, path, branch}`: a worktree of `cwd`'s repository on a new branch `baya/<name>-<time>` from `HEAD`, under `$BAYA_HOME/worktrees`; `path` is `cwd`'s folder inside it. Error reason `not_git` outside a repository |
| `_baya/rename` | `{sessionId, title}` | `{session}`: a name that outranks the agent's own title |
| `_baya/history_page` | `{sessionId, beforeIndex, limit?}` | `{updates, earliestIndex, totalUpdates, hasMore}`: an older page of a long transcript |
| `_baya/ping` | `{}` | `{ts, transport}`: a round-trip probe and the live transport counters |
| `_baya/observability` | `{}` | host, agent, terminal and transport telemetry for the observability screen |
| `_baya/agent_tools` | `{sessionId?, cwd?}` | tools the agent has in that folder, discovered from its config |
| `_baya/write_file` | `{sessionId, path, content, expectedModifiedAt?}` | the saved file `{name,path,size,modifiedAt}`; a stale `expectedModifiedAt` is refused |
| `_baya/file_search` | `{sessionId, query?, limit?}` | `{root, query, files:[…]}`: fuzzy file names under the session |
| `_baya/file_grep` | `{sessionId, query, limit?}` | `{root, query, matches:[{path,line,text}], truncated}` |
| `_baya/clipboard_get` | `{includeImage?}` | `{text, image?, mimeType?}`: the computer's clipboard |
| `_baya/clipboard_set` | `{text}` or `{imageBase64}` | `{}` |
| `_baya/git_branches` | `{sessionId}` | `{current, branches:[{name,current,upstream}]}` |
| `_baya/git_checkout` | `{sessionId, branch, create?}` | `{branch}` |
| `_baya/git_stash` | `{sessionId, action: "list"|"push"|"pop", message?}` | `{ok, stashes?}` |
| `_baya/git_log` | `{sessionId, limit?}` | `{commits:[{hash,subject,author,relative}]}` |
| `_baya/git_commit_diff` | `{sessionId, hash}` | `{hash,subject,author,relative,stat,diff,truncated}` |
| `_baya/git_stage` / `_baya/git_unstage` | `{sessionId, paths?}` | refreshed `_baya/git_status` result |
| `_baya/git_fetch` / `_baya/git_pull` | `{sessionId}` | refreshed status / `{}` |
| `_baya/worktree_list` | `{cwd?}` | `{worktrees:[…]}` |
| `_baya/preview_open` | `{port, path?}` | `{targetPort, proxyPort, authPath, token}`: a cookie-authenticated proxy for a localhost dev server |
| `_baya/preview_list` | `{}` | `{previews:[{targetPort,proxyPort}]}` |
| `_baya/preview_close` | `{port}` | `{closed}` |
| `_baya/terminal_theme` | `{}` | `{theme}`: the desktop terminal's palette |
| `_baya/screen_virtual_display` | `{enabled, width?, height?, fps?}` | virtual-display configuration result from Sunshine/Apollo |
| `_baya/worktree_remove` | `{path}` | `{}`; removes a worktree Baya made, and its branch |

Files the phone attaches to a prompt go as ACP `resource_link` blocks with
`file://` URIs on the computer; the agent reads them itself.

Browsing stays read-only, and `_baya/files`, uploads and downloads cannot
leave the session's folder. An upload is written to a hidden
`.baya-upload-<id>.part` beside its destination and renamed into place when
complete, so an agent never sees half a file; the `git_*` methods act only inside the session's repository.

### A terminal on the computer

`baya attach` sends `{"token", "id", "command":"attach"}` on the host's
control socket (127.0.0.1, its token in `runtime/control.json`, readable by
the user alone). After `{"ok":true}` the socket carries this same JSON-RPC,
one message per line and without Noise: the terminal is a client like a
phone, trusted as the computer's own user, and joins sessions with
`session/load` like one. It is not counted as a phone.

## Host → phone

`_baya/workspaces_changed` carries `{workspaces}` when the computer's list of
herdr workspace names changes.

`session/update` notifications reach every phone attached to the session,
with the session's Baya id. Conversation updates (`user_message_chunk`,
`agent_message_chunk`, `agent_thought_chunk`, `tool_call`,
`tool_call_update`, `plan`, `notice`, `compaction_update`,
`compaction_summary_chunk`) are also kept for replay, folded so each message
and each tool call is stored once in its final state. State updates
(`available_commands_update`, `usage_update`, `config_option_update`,
`current_mode_update`, `session_info_update`) are applied to the session and
the latest commands and usage follow every replay.

Live `session/update` notifications carry `_meta.baya.seq`, numbered per
session from 1; a full replay carries none. The host keeps the last 4,000,
so a phone that drops off (screen off, network change) loads again with
`resume: {epoch, seq}` and is sent only what it missed, instead of replaying
the conversation. The `epoch` is new each time the host starts the session,
so a cursor from before a restart gets the full replay (and no `resumed`).

`session/request_permission` and `elicitation/create` go to every attached
phone, and to phones that attach while they are open. The first answer is
passed to the agent; the host withdraws the question from the other phones
with `$/cancel_request`. `elicitation/complete` is passed on as is.

Terminals live in herdr-core; a phone attaches to one with
`_baya/terminal_attach`, which streams its output as data frames on the
phone's stream id (at most every 150 ms). Its grid and lifetime arrive as
notifications:

```json
{"jsonrpc":"2.0","method":"_baya/terminal_size","params":{"stream":7,"cols":120,"rows":40}}
{"jsonrpc":"2.0","method":"_baya/terminal_closed","params":{"stream":7,"reason":"exit"}}
{"jsonrpc":"2.0","method":"_baya/terminals_changed","params":{}}
```

The phone shows each terminal inside the tool call that embeds it.

Every paired phone also gets the session list as it changes:

```json
{"jsonrpc":"2.0","method":"_baya/session_changed","params":{"session":{"sessionId":"…","cwd":"/code/app","title":"Fix login","updatedAt":"…","_meta":{"baya":{"agent":"claude","agentName":"Claude Code","working":true,"running":true}}}}}
{"jsonrpc":"2.0","method":"_baya/session_removed","params":{"sessionId":"…"}}
```

A session's title is its first prompt's first line until something better
comes: the agent's own title (`session_info_update`, as Claude Code and Codex
send), or, when the agent gives none within seconds, a short title the host
asks Pi's default model for (`pi -p --no-session --no-tools`), in the
language of the first message. A rename (`_baya/rename`) outranks them all;
a name only ever gives way to a stronger source.

File transfers report as they go:

```json
{"jsonrpc":"2.0","method":"_baya/upload_progress","params":{"uploadId":"…","received":524288}}
{"jsonrpc":"2.0","method":"_baya/stream_end","params":{"stream":7,"size":70000,"sent":70000}}
```

`upload_progress` comes every 512 KiB written and at the end (with `error`
when writing failed); the phone keeps at most 4 MiB unacknowledged. A
download's `stream_end` follows its last data frame; `sent` short of `size`
(or an `error`) means it stopped early, and the phone reopens from what it
has.

## Zero-trust UDP relay fallback (Symmetric NAT)

When both host and phone sit behind Symmetric NATs or strict firewalls where
RFC 5389 STUN + `_baya/p2p_punch` cannot establish a direct UDP path, either
side may route opaque BayaQUIC datagrams through a stateless `baya relay`
server (`BAYA_RELAY_URL=udp://host:7482`):

- Room ID: `roomId = SHA-256("baya-relay-v1:" || hostEd25519PubKey)[0..16]` (16 bytes).
- `PKT_RELAY_REGISTER (0x0b)`: `[0x0b][16-byte roomId]` — keeps the NAT pinhole open (20s interval).
- `PKT_RELAY_ACK (0x0c)`: `[0x0c][16-byte roomId]` — server acknowledgement.
- `PKT_RELAY_DATA (0x0d)`: `[0x0d][16-byte roomId][opaque Noise_IKpq BayaQUIC packet]`.

The relay server never holds identity keys, never decrypts payloads, and never
persists state. If a direct UDP packet subsequently arrives and passes RFC 9000
`PATH_CHALLENGE` / `PATH_RESPONSE`, the host migrates the session off the relay
onto direct UDP seamlessly.

## State

The host keeps `$BAYA_HOME` (default `~/.baya`):

```text
config.json        agents and the default agent
identity.json      computer identity (headless fallback when OS keyring is unavailable)
peers.json         paired phone keys
pane-aliases.json  stable Baya session ids for moved herdr panes
pane-mirrors.json  herdr-core terminal ↔ herdr TUI mirror tabs
sunshine.json      local Sunshine web account (Windows remote control)
phone.json         the phone adb is connected to, when it is
tunnel.json        a VPN-free HTTPS tunnel URL, when one is configured
cache/             verified native addon copy for single-executable builds (0700)
tmp/images/        phone photos forwarded to pane agents (pruned after 24 h)
worktrees/         parallel-run git worktrees
tools/             mobile-mcp for the phone tools
update-key.pem     release public key pinned by the first signed update (0600)
runtime/           control socket info, pending pairing token
logs/host.log
```

The phone keeps its pairings and each computer's last session list, so the
list shows before a connection is up. Conversations always come from the
computer.
