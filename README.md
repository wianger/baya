<div align="center">

<img src="branding/mark.svg" width="112" alt="">

# Collie

</div>

Your coding agents, on all your computers, from your phone.

Collie herds the agents you run with [herdr](https://herdr.dev): their
sessions and terminals on every computer, gathered on your phone, barking
when one needs you. (Collie is its own project, not made by herdr.)

Collie runs agents that speak the [Agent Client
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
- **The desktop.** On a Windows host, the phone can show the host's main
  screen as it is, streamed by Sunshine and Moonlight over a direct
  Tailscale path. The display layout is left alone.
- **On the computer**, `collie` with no command opens the desk: the same
  inbox and sessions in a terminal, with the host's shells beside them and
  a search over every session.

## Programs

| program | what it is |
|---|---|
| `collied` | The host daemon: the Tailnet, sessions, terminals, approvals and the desktop |
| `acp-worker` | One per session: runs the agent over ACP and keeps the session's log |
| `collie` | Opens the desk; installs and updates the host, and sets up the desktop |
| `collie-desktop` | The desk itself, the terminal client on the host, which `collie` runs |
| Collie for Android | The phone app (`dev.wianger.collie`, Android 13 or later) |

## Setting up

### 1. The Tailnet

Install [Tailscale](https://tailscale.com/download) on each computer and on
the phone, all in one Tailnet.

- **Tag each computer as a host.** In the Tailnet's [access
  controls](https://login.tailscale.com/admin/acls), give the tag an owner:

  ```json
  "tagOwners": { "tag:collie-host": ["autogroup:admin"] }
  ```

  Then add the tag to each computer under
  [Machines](https://login.tailscale.com/admin/machines) → *Edit ACL tags*,
  or with `tailscale up --advertise-tags=tag:collie-host`.
- **Leave the phone untagged**, signed in as you. Collie lets in
  untagged devices of the users you name, and other Collie hosts.
- On Linux, let your user talk to `tailscaled`:
  `sudo tailscale set --operator=$USER`.

### 2. The host

Download `collie-linux-x86_64` or `collie-windows-x86_64.exe` from the
newest `collie-v…` [release](https://github.com/wianger/baya/releases) into
the directory the programs will live in. Rename it to `collie` (or
`collie.exe`); on Linux, also `chmod +x` it. Then:

```sh
collie update      # installs the release in versions/<x.y.z>/ beside it
```

`collie update` trusts a release only when it is signed with the key built
into `collie` (see [releasing](docs/releasing.md)). It leaves `collie`,
`collied` and `collie-desktop` in the directory as small launchers that run
the version installed. Run it again at any time to update: the old version
stays until no process runs it, so running sessions keep their worker until
they end. If collied does not come up on the new version, the old one runs
again.

Then write the host's configuration and start it:

```sh
collie init               # writes ~/.collie/collie.toml
collie service install    # runs collied now and at every login
collie doctor             # checks it all, saying how to fix what is not
```

The data directory is `~/.collie` (`%LOCALAPPDATA%\Collie` on Windows);
`--root <dir>` picks another, for every command. Once the service is
installed, `collie` uses its directory.

`collie init` asks Tailscale whose phone may use the host: the one person
whose own devices this computer sees, or the one `--user <id>` names when
there are several. It adds the ACP agents it finds on `PATH`. The file it
writes, `<data dir>/collie.toml`, can be edited at any time:

```toml
[tailnet]
users = [123456789]            # Tailscale user IDs whose own devices are clients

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

- **Agents**: any command that speaks ACP on stdin and stdout, for example
  Claude Code through `claude-agent-acp`, Codex through `codex-acp`, Pi
  through `pi-acp`, DeepSeek Harness through `dsh acp`. Each agent signs
  in the way it normally does on that computer. On Windows, an agent
  installed by npm is named with its `.cmd`.
- An unknown key in `collie.toml` is an error, and collied says which.

No administrator rights are needed for the service. On Linux it is a
systemd user unit (`loginctl enable-linger` keeps it running while you are
logged out); on Windows, a scheduled task that starts at login. It keeps
the `PATH` it was installed with: install again after changing it.

```sh
collie service status | start | stop | logs
collie service uninstall    # sessions already running carry on
```

collied listens on port 27310 of the host's Tailscale address, and only
there.

**A Windows host and a WSL host on one computer.** Each is a host of its
own: WSL needs a `tailscaled` of its own, so that it is a Tailnet node
apart from Windows. Under WSL's mirrored networking the two share one
table of ports, so the second to start finds 27310 taken; `collie doctor`
says the line to add to `%UserProfile%\.wslconfig` (`ignoredPorts`) and
when to restart WSL. Collie never edits that file itself.

### 3. The phone

Install `collie-<version>.apk` from the same release. Under **Hosts**, add
one host by the name `collie init` and `collie doctor` give. The others are found through it.
Allow notifications, so that approvals reach the lock screen.

The phone and the hosts must run the same release: a phone and a host of
different releases refuse each other and say so.

### 4. The desktop (Windows hosts, optional)

Install [Sunshine](https://github.com/LizardByte/Sunshine)
(`winget install LizardByte.Sunshine`). Then, once, in an administrator
terminal:

```powershell
collie screen setup
```

This sets Sunshine to stream the main screen as it is, without changing
the display layout, and to accept connections from the Tailnet only. The
phone then offers **Desktop** for that host, while its path to the host is
direct, and shows what the host's screen shows. The first time, the phone
pairs with Sunshine by a PIN it fills in itself.

## Documentation

- [PROTOCOL.md](PROTOCOL.md): how the devices talk, and the trust model.
- [docs/development.md](docs/development.md): building and testing.
- [docs/releasing.md](docs/releasing.md): versions and releases.
- [docs/design.md](docs/design.md): the design, and a record
  of how each part was built.

## License

The Rust crates and tooling are MIT. The Android app is GPL-3.0, because it
includes Moonlight's streaming core (see `apps/android/NOTICE`).
