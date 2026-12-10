<div align="center">

<img src="branding/mark.svg" width="112" alt="">

# Cockpit

</div>

Your coding agents, on all your computers, from your phone.

Cockpit runs agents that speak the [Agent Client
Protocol](https://agentclientprotocol.com) (ACP), such as Claude Code, Codex,
Pi and DeepSeek Harness, on your Windows and Linux computers. You start them,
follow them and answer them from an Android phone, or from a terminal on any
of those computers. Every device is a node of your own
[Tailscale](https://tailscale.com) Tailnet. Tailscale connects and encrypts
them; nothing goes through a server of ours.

## What it does

- **One inbox for every host.** The sessions of all your computers, live,
  with what each is doing and what it waits for. The phone connects to each
  host directly and learns the others from any one of them.
- **Approvals on the lock screen.** When an agent asks permission, the
  phone shows it as a notification with the agent's own choices. It stays
  connected in the background for this, with no push service in between.
  Several phones can answer; the first answer counts and the others are
  told who decided.
- **Sessions in full.** Messages, thinking, tool calls, diffs and plans
  stream as the agent writes them. History loads as you scroll, and
  Markdown and code are highlighted. You can prompt, steer a running turn,
  cancel it, change the agent's mode and model, and attach files.
- **Sessions that outlive everything.** Each session runs in its own worker
  process. Closing the app, losing the network or restarting the host
  daemon does not stop the agent; reconnecting picks up from the last event
  the phone has.
- **Terminals.** The host's terminals (herdr's `hc`) appear on the phone,
  drawn on the GPU from the host's own terminal emulator, so the screen is
  exactly the host's.
- **Agents working together.** An agent can start sessions on any host
  (in place, in a git worktree or in a snapshot), send them work, wait for
  them and read their results. Cycles of sessions waiting on each other are
  detected and broken.
- **The desktop.** On a Windows host, the phone can show a virtual monitor
  of the phone's own size, streamed by Sunshine and Moonlight over a direct
  Tailscale path. The host's own screen is never touched.
- **On the computer**, `cockpit-desktop` is the same inbox and sessions in
  a terminal, with the host's shells beside them and a search over every
  session.

## Programs

| program | what it is |
|---|---|
| `cockpitd` | The host daemon: the Tailnet, sessions, terminals, approvals and the desktop |
| `acp-worker` | One per session: runs the agent over ACP and keeps the session's log |
| `cockpit` | Installs and updates the host, and sets up the desktop |
| `cockpit-desktop` | The terminal client on the host |
| Cockpit for Android | The phone app (`dev.wianger.cockpit`, Android 13 or later) |

## Setting up

### 1. The Tailnet

Install [Tailscale](https://tailscale.com/download) on each computer and on
the phone, all in one Tailnet.

- **Tag each computer as a host.** In the Tailnet's [access
  controls](https://login.tailscale.com/admin/acls), give the tag an owner:

  ```json
  "tagOwners": { "tag:cockpit-host": ["autogroup:admin"] }
  ```

  Then add the tag to each computer under
  [Machines](https://login.tailscale.com/admin/machines) → *Edit ACL tags*,
  or with `tailscale up --advertise-tags=tag:cockpit-host`.
- **Leave the phone untagged**, signed in as you. Cockpit lets in
  untagged devices of the users you name, and other Cockpit hosts.
- On Linux, let your user talk to `tailscaled`:
  `sudo tailscale set --operator=$USER`.

### 2. The host

Download `cockpit-linux-x86_64` or `cockpit-windows-x86_64.exe` from the
newest `cockpit-v…` [release](https://github.com/wianger/baya/releases) into
the directory the programs will live in. Rename it to `cockpit` (or
`cockpit.exe`); on Linux, also `chmod +x` it. Then:

```sh
cockpit update      # fetches cockpitd, acp-worker and cockpit-desktop beside it
```

`cockpit update` trusts a release only when it is signed with the key built
into `cockpit` (see [releasing](docs/releasing.md)). Run it again at any
time to update; running sessions keep their worker until they end.

Choose a data directory, for example `~/.cockpit`. Write
`<data dir>/cockpit.toml`:

```toml
[tailnet]
users = [123456789]            # your Tailscale user ID (below)

[agents.claude]
command = ["claude-agent-acp"]
read_only_mode = "plan"        # optional: the mode of read-only sessions

[agents.codex]
command = ["codex-acp"]

[repos]                        # optional: names other hosts may start sessions in
web = "/home/me/src/web"

[terminal]
hc = "/opt/herdr/hc"           # optional: herdr's hc, if it is not on PATH
```

- **Your user ID**: on the computer, `tailscale whois --json <the phone's
  Tailscale IP>` shows it as `UserProfile.ID`.
- **Agents**: any command that speaks ACP on stdin and stdout. For example:
  - Claude Code through `claude-agent-acp`;
  - Codex through `codex-acp`;
  - Pi through `pi-acp`;
  - DeepSeek Harness through `dsh acp`.

  Each agent signs in the way it normally does on that computer.
- An unknown key in `cockpit.toml` is an error, and cockpitd says which.

Run cockpitd as a service of your user. No administrator rights are needed:

```sh
cockpit service install --root ~/.cockpit
cockpit service status
```

On Linux this is a systemd user unit (`journalctl --user -u cockpitd`
shows its lines; `loginctl enable-linger` keeps it running while you are
logged out). On Windows it is a scheduled task that starts at login and
writes to `<data dir>\logs\cockpitd.log`. `cockpit service uninstall`
removes it; sessions already running carry on.

### 3. The phone

Install `cockpit-<version>.apk` from the same release. Under **Hosts**, add
one host by its Tailscale name or IP. The others are found through it.
Allow notifications, so that approvals reach the lock screen.

The phone and the hosts must run the same release: a phone and a host of
different releases refuse each other and say so.

### 4. The desktop (Windows hosts, optional)

Install [Sunshine](https://github.com/LizardByte/Sunshine)
(`winget install LizardByte.Sunshine`) and the [Virtual Display
Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver). Then,
once, in an administrator terminal:

```powershell
cockpit screen setup --root <data dir>
```

This sets Sunshine to capture only the virtual monitor and to accept
connections from the Tailnet only. The phone then offers **Desktop** for
that host, while its path to the host is direct. The first time, the phone
pairs with Sunshine by a PIN it fills in itself.

## Documentation

- [PROTOCOL.md](PROTOCOL.md): how the devices talk, and the trust model.
- [docs/development.md](docs/development.md): building and testing.
- [docs/releasing.md](docs/releasing.md): versions and releases.
- [docs/cockpit-design.md](docs/cockpit-design.md): the design, and a record
  of how each part was built.

## License

The Rust crates and tooling are MIT. The Android app is GPL-3.0, because it
includes Moonlight's streaming core (see `apps/android/NOTICE`).
