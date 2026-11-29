# Baya Wire Protocol

Baya speaks the [Agent Client Protocol](https://agentclientprotocol.com) (ACP
v1) end to end:

```text
phone (ACP client) ⇄ Baya host (ACP agent to the phone, ACP client to agents) ⇄ agent processes
```

To the phone, a computer is one ACP agent whose sessions run on whichever
agent each was created with. The host starts an agent process when a session
is used, keeps the transcript, and fans updates and permission questions out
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

The host listens on loopback; `tailscale serve` publishes it at
`https://<computer>.<tailnet>.ts.net/baya-pair/<label>`, where the label is
`windows`, `wsl`, `linux` or `macos`, so two hosts can share one computer.
Under that path:

- `GET …/info` → `{"label","name","key"}` and `POST …/pair` → a pairing code,
  only for callers whose `Tailscale-User-Login` is the computer's own account
  (403 otherwise; responses carry `Cache-Control: no-store`);
- `…/direct` is the phone's WebSocket.

## Security

Each computer has one long-lived Ed25519 identity, stored in the operating
system keyring (or a protected file on headless machines). Each phone has its
own Ed25519 owner identity. For Noise both are used as X25519 keys (the
private scalar per RFC 8032 §5.1.5, the public key by the birational map).

### Noise

Every WebSocket frame is binary. The connection opens with a
[Noise](https://noiseprotocol.org/noise.html) handshake:

```text
Noise_IK_25519_ChaChaPoly_SHA256, prologue "baya/1"
  <- s                      the phone knows the computer's key from pairing
  -> e, es, s, ss           payload {"ed25519":"<phone identity, base64>"}
  <- e, ee, se              payload {}
```

One round trip authenticates both sides, and the ephemeral keys give
forward secrecy: a stolen identity key cannot decrypt recorded traffic. The
computer checks that the phone's claimed Ed25519 key maps to the static key
the handshake proved, and uses it as the phone's identity.

After the handshake every frame is one Noise transport message whose
plaintext is a flag byte (`1` for the last piece) and a piece of a JSON-RPC
message, so messages larger than Noise's 64 KiB limit span several frames.
Flag `2` is a data frame instead, file bytes outside JSON:
`[2][stream u32 BE][offset u64 BE][bytes]`, up to 64 000 bytes. Each side
sends a message's pieces back to back, so a data frame falls between
messages, never inside one. The phone picks the stream ids.
The nonce counters reject any replayed, reordered, dropped or forged frame;
the computer then closes the connection (`4002`). Nothing in between,
`tailscale serve` included, can read or change a byte.

Both implementations are pinned to the cacophony IK vector
(`.orchestration/contracts/noise_ik_vector.json`) and to a Baya handshake
vector (`noise_baya_vector.json`, from `host/test/make-noise-vector.ts`).

The host closes the socket with `4003 unpaired` when the phone's pairing is
revoked (`baya unpair`), at once.

## Pairing

`baya pair` (or `GET …/pair`) issues a random single-use token, valid for up
to ten minutes:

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
  "agentInfo": {"name": "baya", "title": "Baya", "version": "4.0.0"},
  "agentCapabilities": {
    "loadSession": true,
    "promptCapabilities": {"image": true, "audio": false, "embeddedContext": false},
    "sessionCapabilities": {"list": {}, "close": {}, "delete": {}}
  },
  "authMethods": [],
  "_meta": {"baya": {"hostname": "studio", "screen": true, "agents": [{"id": "claude", "name": "Claude Code", "available": true}]}}
}
```

Standard ACP methods, with Baya's meaning:

| Method | |
|---|---|
| `session/list` | Every active pane session on the computer, newest first by `updatedAt`. `SessionInfo._meta.baya` carries `agent`, `agentName`, `working`, `running`, `workspace`, `inWindow`, `question`, and `terminal`. |
| `session/new` | `{cwd, _meta.baya.agent, _meta.baya.space?, _meta.baya.agentSessionId?}`; starts an agent in a herdr pane (or adopts an existing conversation by validated `agentSessionId`) and attaches this phone. |
| `session/load` | Replays up to the last 800 transcript updates as `session/update` notifications, sends current `usage_update`, `queue_update`, `available_commands_update`, and answers with `configOptions`, `modes` and `_meta.baya`. |
| `session/prompt` | Sends text, image file paths (stored under `$BAYA_HOME/tmp/images`), or `resource_link` paths into the pane. |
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
| `_baya/session_to_window` | `{sessionId}` | `{session}`: moves a herdr TUI session into the herdr-app window (herdr-core) |
| `_baya/pane_screen` | `{sessionId}` | `{text, rows}`: visible screen snapshot of the session's pane |
| `_baya/pane_input` | `{sessionId, keys?, text?}` | `{}`: sends keys or text straight to the session's pane |
| `_baya/question_answer` | `{id, answer}` | `{}`: answers a queued Claude Code hook question (permission / AskUserQuestion) |
| `_baya/terminal_list` | `{}` | `{available, terminals}`: live herdr-core terminals on the computer |
| `_baya/terminal_run` | `{cwd?, command?, args?, cols?, rows?, agent?}` | `{address}`: starts a new herdr-core terminal |
| `_baya/terminal_session` | `{sessionId}` | `{address}`: returns the herdr-core terminal address backing a session |
| `_baya/terminal_attach` | `{terminal, stream, cols?, rows?}` | `{cols, rows}`: attaches live binary output of `terminal` onto data frame `stream` |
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

`session/update` notifications reach every phone attached to the session,
with the session's Baya id. Conversation updates (`user_message_chunk`,
`agent_message_chunk`, `agent_thought_chunk`, `tool_call`,
`tool_call_update`, `plan`, `notice`, `compaction_update`,
`compaction_summary_chunk`) are also kept for replay, folded so each message
and each tool call is stored once in its final state. State updates
(`available_commands_update`, `usage_update`, `config_option_update`,
`current_mode_update`, `session_info_update`) are applied to the session and
the latest commands and usage follow every replay.

Live `session/update` and `_baya/terminal` notifications carry
`_meta.baya.seq`, numbered per session from 1; replays carry none. The host
keeps the last 4,000 (a terminal only its newest snapshot), so a phone that
drops off (screen off, network change) loads again with
`resume: {epoch, seq}` and catches up with what it missed instead of
replaying the conversation. The `epoch` is new each time the host starts the
session, so a cursor from before a restart gets the full replay.

`session/request_permission` and `elicitation/create` go to every attached
phone, and to phones that attach while they are open. The first answer is
passed to the agent; the host withdraws the question from the other phones
with `$/cancel_request`. `elicitation/complete` is passed on as is.

Terminals an agent runs stream to attached phones, at most every 150 ms, and
are kept with the transcript and replayed on attach:

```json
{"jsonrpc":"2.0","method":"_baya/terminal","params":{"sessionId":"…","terminalId":"term-…","output":"…","truncated":false,"exitStatus":{"exitCode":0,"signal":null}}}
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
cache/             verified native addon copy for single-executable builds (0700)
tmp/images/        phone photos forwarded to pane agents (pruned after 24 h)
worktrees/         parallel-run git worktrees
tools/             mobile-mcp for the phone tools
runtime/           control socket info, pending pairing token
logs/host.log
```

The phone keeps its pairings and each computer's last session list, so the
list shows before a connection is up. Conversations always come from the
computer.
