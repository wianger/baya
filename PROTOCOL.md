# Collie protocol

How Collie's devices talk: phones and hosts over the Tailnet, and each
host's programs among themselves. The types in `crates/core-schema` are the
definition; this page is the map. The design and its reasons are in
[docs/design.md](docs/design.md).

## Trust

- **The network is a personal Tailnet.** Every device, hosts and phones,
  is a node of one Tailnet. Tailscale gives each its identity, encrypts
  (WireGuard) and finds the way through NATs. Collie adds no encryption,
  certificates, pairing or relay of its own.
- **Roles come from Tailscale identity.** A host checks every incoming
  TCP connection with the LocalAPI's `WhoIs` on the peer's address:
  - a node with the host tag (`[tailnet] host_tag`, default
    `tag:collie-host`) is a **host**;
  - an untagged node of one of the configured users (`[tailnet] users`) is
    a **client**;
  - anything else, including nodes shared in from another Tailnet and
    nodes whose key expired, is closed with `Unauthorized`.
- **Leaving the Tailnet ends access.** The host follows the Tailnet's
  changes (IPN bus, plus a 5 s poll) and, within a second, closes every
  connection of a peer that left or lost its role (`Removed`).
- **The agent is the agent harness's business.** What an agent may do is
  decided by its own permission modes and approvals (Claude Code, Codex,
  …). Collie runs it as the host's user and relays its questions; it
  sandboxes nothing.
- **On the host**, a session's worker listens on a Unix socket in a `0700`
  directory and checks the peer's UID (`SO_PEERCRED`), or on a named pipe
  open to its owner only (SDDL `D:P(A;;GA;;;OW)`, remote clients
  rejected).
- **Releases** are trusted only by an Ed25519 signature over `SHA256SUMS`,
  checked against the key built into `collie` (see
  [releasing](docs/releasing.md)).

## Connections

Only the dialer opens connections; phones never listen. A host listens on
TCP port **27310**, bound to its own Tailscale addresses only.

### Hello

Every TCP connection starts with both sides sending the **frozen Hello**
(`crates/core-schema/src/frozen/hello.rs`, locked by
`contracts/hello.bin`):

| bytes | field |
|---|---|
| 4 | magic `COLL` |
| 32 | `WIRE_HASH` of the sender |
| 2 | build version length, big endian |
| n | build version, UTF-8 |

`WIRE_HASH` is a SHA-256 over the whole wire schema, computed at compile
time. If the two hashes differ, each side sends a **Reject** (`COLX`, reason
1, its build version) and closes: the app then names both versions, and
neither side tries to read the other's frames. Nothing is negotiated:
phone and hosts run the same release.

### Frames

After the Hello, a connection carries `[len u32 BE][payload]` frames of at
most 8 MiB; the payloads are [postcard](https://postcard.jamesmunns.com).
Five length words above that limit are the transport's own and never reach
the application:

| word | meaning |
|---|---|
| `FFFF_FFFF` + 1 byte | close, with a reason (`crates/core-schema/src/net.rs`) |
| `FFFF_FFFE` | heartbeat ping |
| `FFFF_FFFD` | heartbeat pong |
| `FFFF_FFFC` | end of the sender's stream |
| `FFFF_FFFB` + `u32` ms | heartbeat pace both sides should keep (0: each its own) |

A connection that ends without a close or an end marker was lost, never
finished.

### A link: its connections

Two devices talk over a **link** of TCP connections, which live and end
as one (`crates/core-schema/src/net.rs`). A phone or desktop and a host
(`LinkKind::ClientHost`) use all four channels; two hosts
(`LinkKind::HostHost`) only collaborate, over Ch0 alone.

| channel | Nagle | carries |
|---|---|---|
| Ch0 Control | off | requests, replies and notices; approvals; the heartbeat |
| Ch1 Live | off | the tails of watched sessions and the text in flight |
| Ch2 Terminal | off | every terminal's screen and input, each frame naming its terminal |
| Bulk | on | history pages, terminal history rows, blobs and uploads |

1. The dialer opens Ch0 and, after the Hello, sends `ChannelBind::Primary`.
2. The acceptor checks the peer (`WhoIs`), numbers the link with a
   `ConnEpoch` and answers `PrimaryReady { conn_epoch, acceptor, kind }`:
   `kind` names the channels the link has, from who the dialer is.
3. The dialer opens the others, each sending
   `ChannelBind::Secondary { conn_epoch, channel }`.
4. All of them from the same peer within 5 s make the link; otherwise all
   are closed (`Protocol`).

When any of them fails, or Ch0's heartbeat goes unanswered, all close
together and the link ends once. The heartbeat is a ping every 15 s,
with 5 s for its pong. A phone in the background asks for 120 s, so its
radio can sleep, and goes back to the default when it returns to the
foreground. A side can only slow the other side's heartbeat, never speed it
up, and never beyond 300 s.

## Channels

### Ch0 Control (`control.rs`)

`Control` is `Request { id, body }`, `Reply { id, body }` or `Notice`.

- A host's first frame is `Notice::Welcome` (`PeerWelcome`). It tells the
  peer:
  - the host's device ID and name, and the peer's own device ID;
  - the other Collie hosts on the Tailnet, so a phone that knows one host
    finds them all and connects to each directly;
  - whether this host can show its desktop.

  Then come the path (`Direct`, or `Relay` with its DERP region) and, from
  host to host, the repository aliases this host accepts.
- **Host to client:**
  - the host's sessions as they change (the Inbox);
  - approvals an agent waits on, and their withdrawal;
  - who decided an approval.

  A client asks to start, resume and delete sessions; to prompt, steer,
  cancel or reconfigure a live one; to search; to decide an approval; and
  to start, pair and stop the remote desktop. A command to a live session
  comes to `Turn { turn, queued }` for a prompt or a steer, `Done` for
  the rest, or a `Refused` naming why: the worker's own IPC replies never
  reach the network.
- **Importing:** `Importable { agent, only }` lists the sessions an agent
  keeps itself (ACP `session/list`, every page in one agent process), each
  with the session it already is on this host; `complete` is false past
  2,000 of them or 30 s, and `only` asks for one directory's. `Import {
  agent, agent_session }` makes a session of one, with its history
  replayed: where it works, its title and further directories are the
  agent's own listing's on the host, never the client's. It is answered
  `Created` once the session is live, at once with the session it already
  is, or `Refused` (`NoListing`, `NoSuchSession`, `NotADirectory`, `Agent`
  with the agent's words); nothing is left of a refused import.
- **A bound session never starts afresh:** when the agent will not reopen
  the session a log is bound to, its worker stops and the log says why
  (`StateField::Unopened { why, gone }`, cleared once it opens). `gone`
  (the session is gone, or the agent cannot reopen sessions): a new
  session goes on; otherwise (authentication) resuming may. A resume that
  meets it is refused with the agent's words.
- **Host to host:** sessions working with sessions (`collab.rs`): spawn,
  send, wait and read on behalf of an agent. A spawn budget limits how
  many sessions an agent can start. Edge-chasing probes find wait cycles
  between hosts and break them.
  - Each `Request::Session` carries `asked`, the asking host's number for
    it, never reused while it runs. When the agent's call is cancelled,
    or its worker goes, `Notice::Withdraw { asked }` takes the request
    back, and `Notice::CancelWait { caller, asked }` takes a wait out of
    the other host's queues: a cancelled wait holds nothing and closes no
    cycle.

### Ch1 Live (`live.rs`)

A client watches a session from the last `updated_seq` it holds. The host
sends the persisted events after it, then `CaughtUp`, then each event as
it happens, plus the text the agent is still writing (never stored).

A watch ends with `Ended { session, ending }`: `Stopped` when no worker
runs the session, `Failed(why)` when the watch failed while its worker
runs on. A client watches a failed one again, after a while.

Events (`event.rs`) are upserts of whole entities: messages, tool calls,
plans and approvals. They follow ACP v2's model; the worker upgrades v1
agents into it. Replaying any event again, or in any order, leaves the
same state.

### Ch2 Terminal (`term.rs`)

The host runs the only terminal emulator (libghostty-vt) and sends what it
shows:

- a snapshot when a client opens a terminal;
- then diffs of the rows that changed, merged to at most 60 a second, with
  frames dropped when the client falls behind.

The phone draws the rows as they are; keys, pastes and resizes go back
up. One `Input` frame holds at most `MAX_INPUT` bytes: a longer paste goes
in several. `Run { id }` and `Kill { id }` are answered by `Ran { id }`
and `Killed { id }`, with the host's reason if it could not. Rows that
scrolled off the screen are asked for over Bulk, numbered within the
terminal's history generation, which a resize's reflow renews.

### Bulk (`bulk.rs`)

Each answer names its request's `id`; answers do not come in order:

- history pages of a session's log, answered at once;
- rows of a terminal's history (`Rows`), answered at once, or refused
  when their generation has passed;
- blobs (attachments, images), read whole, checked against their hash and
  size, and streamed in chunks ended by `BlobEnd`. Up to four go at once,
  taking turns chunk by chunk; the rest wait their turn, while every other
  request is still answered between chunks. `Cancel { id }` stops a blob,
  on its way or waiting;
- uploads, collected from their chunks (nothing else may come meanwhile)
  and answered with `Stored` or `Failed`.

## Remote desktop

Windows hosts only, and only while the phone's path to the host is direct.

1. Ch0 carries `ScreenStart`.
2. The host answers with Sunshine's port and the size of its main screen,
   which Sunshine streams as it is.
3. The phone asks for a stream of that screen's shape, as large as the
   phone shows it.
4. The phone's Moonlight core connects to the host's Tailscale address. The
   video never passes through Collie, and Sunshine accepts only Tailnet
   addresses.

Each `ScreenStart` answers with a `hold`, which `ScreenPair` and
`ScreenStop` name: a stop meant for an earlier start, as from a view
closed while the next one opened, never ends a later stream. The first
time, a one-time PIN pairs the phone with Sunshine (`ScreenPair`).
`ScreenStop`, Ch0 ending or the path turning to a relay ends the stream.

## On the host

- **Worker IPC** (`worker.rs`): each session's `acp-worker` is its own
  process. It speaks ACP to the agent and keeps the session's database.
  collied and `collie-desktop` talk to it over local IPC. The IPC has
  its own hash, `WORKER_HASH`, so a worker left running across an update
  is recognised as older instead of misread. A caller's connection
  closing withdraws what its MCP calls still wait for
  (`FromWorker::Withdraw`).
- **Agents** speak [ACP](https://agentclientprotocol.com), v1 or v2, on the
  worker's stdin and stdout.
- Sessions reach each other through the worker's Coordination MCP server.
  collied carries the calls between hosts.

## Changing the protocol

Any change to a wire type changes `WIRE_HASH`. The `contracts` test then
fails until the golden vectors are regenerated with
`cargo xtask gen-contracts`. That is intended: a changed schema is a new
protocol, and older peers are refused, never translated.
