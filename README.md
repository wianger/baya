<div align="center">

<img src="branding/baya-mark.svg" width="112" alt="Baya">

# Baya

### Your coding agents, from your phone.

**Claude Code, Codex, Pi, DeepSeek Harness and Antigravity.**<br>
Start sessions on your computers, follow them live, answer their questions,
review and commit their changes, give one task to several agents side by
side, and open the site they are building on your phone.

[![App](https://img.shields.io/github/v/release/wianger/baya?filter=app-v*&include_prereleases&label=app&color=111111)](https://github.com/wianger/baya/releases?q=app-v)
[![Host](https://img.shields.io/github/v/release/wianger/baya?filter=host-v*&label=host&color=111111)](https://github.com/wianger/baya/releases?q=host-v)
[![License](https://img.shields.io/badge/license-MIT%20host%20%C2%B7%20GPL--3.0%20app-111111)](LICENSE)<br>
![Android](https://img.shields.io/badge/Android-3DDC84?logo=android&logoColor=white)
![macOS](https://img.shields.io/badge/macOS-000000?logo=apple&logoColor=white)
![Windows](https://img.shields.io/badge/Windows-0078D4?logo=windows&logoColor=white)
![Linux](https://img.shields.io/badge/Linux-FCC624?logo=linux&logoColor=black)

</div>

Baya drives coding agents on your computers from your phone. The Android app
speaks [Agent Client Protocol](https://agentclientprotocol.com) (ACP) to the
Host over an encrypted connection. On the computer, the agent runs in its
own herdr terminal, and Baya mirrors its conversation record into the chat.

## What it does

- **Sessions on any of your computers**: pick a folder and an agent; follow
  its thinking, tool calls, diffs and terminals as they stream; answer its
  permission questions and forms. Back from a locked screen or a new
  network, the phone catches up with only what it missed and follows the
  live session again. Older history loads as you scroll up. A dot marks
  sessions that have new activity.
- **In your pocket**: while an agent works, it stays in the status bar
  (a Live Update on Android 16, counting up the turn); when one finishes
  or asks for approval with the app closed, you are told, and can allow or
  reject, or reply with the next instruction, right from the notification.
- **From anywhere on the phone**: share an error, a link or any text to
  Baya from another app and it waits on the overview for the session you
  pick; long-press the app icon to jump back into a recent session.
- **Edit and resend**: put a sent message back in the composer to change
  and resend it.
- **The computer's terminals**: every terminal that
  [herdr-core](https://github.com/herdrdev/herdr-core) keeps on the
  computer (an agent's own TUI, a shell, a dev server) opens on the phone,
  live, made for a phone: it opens to read, pinch sets the text size and
  with it the columns the program lays out for, a line is written with
  the phone's keyboard (autocorrect, voice, paste) and sent as one, Esc,
  Ctrl, Tab and arrows sit over it, and when an agent asks, its answers
  (1, 2, y, n, Enter) are buttons. Start a shell or an agent there from
  the phone. Terminals outlive every connection: drop
  off the train's Wi-Fi, come back on 5G, and the screen is as it is now,
  not a replay; on the computer, `hc attach` takes over the same one. The
  ones waiting for you (an agent asking, through herdr's status protocol)
  come first.
- **Quick replies**: once the agent answers, what you send most (or
  "Continue", "Run the tests") waits over the composer: tap to send, hold
  to edit first. Learned on the phone, never uploaded.
- **Continue what started elsewhere**: "Conversations on this computer"
  lists what Claude Code, Codex, Pi and other agents did outside Baya, in
  a terminal or an editor, across every folder; pick one and it continues
  here with its history (one still open somewhere is flagged first).
- **Pin sessions**: hold any session (or use its ⋯) to pin it; pinned
  ones lead the overview and the session list, on this phone only.
- **Desktop workspaces**: the phone's workspace picker lists workspaces
  from herdr and herdr-app, including ones without a running agent.
- **Mention files**: type `@` in the composer to pick files of the
  session; they go with the message as links the agent opens.
- **Parallel runs**: give the same task to Claude Code, Codex and Pi at
  once, each in its own git worktree and branch, then compare their replies
  and changes on one board and send follow-ups to all of them.
- **Files both ways**: send a PDF, log or archive from the phone into the
  session's folder (or attach it to a prompt for any agent), and save or
  share any file of the session on the phone. Up to 100 MB, over the same
  encrypted connection.
- **See files**: images, PDFs, video and audio, SVG, CSV tables and
  Jupyter notebooks open on the phone; archives list their files, and office
  documents show as PDF when the computer has LibreOffice.
- **The phone for agents**: pair the computer's adb with the phone's
  Wireless debugging over the tailnet, and agents test on the phone itself:
  screenshots, taps, logs, installing an APK.
- **Review**: per-file diffs, revert a hunk, commit, push and open a pull
  request.
- **Private**: Noise end-to-end encryption over Tailscale; nothing goes
  through a server of ours.

## Components

| Path | Purpose |
|---|---|
| `host/` | The `baya` command and resident host (TypeScript), shipped as one executable |
| `app/` | The Android app (Flutter, `dev.wianger.baya`) |
| `branding/` | The mark, icon layers and banner, generated from one script |
| `PROTOCOL.md` | Wire protocol (ACP plus Baya's extensions) and security model |
| `docs/` | [Development](docs/development.md) and [releasing](docs/releasing.md) |

## Quick start

Requirements:

- One of the [supported agents](#agents), with its desktop CLI installed
- [Tailscale](https://tailscale.com/download) on the computer and the phone,
  signed in to the same account
- herdr or herdr-app on the computer to start and follow agent sessions.
  The phone terminal uses [herdr-core](https://github.com/herdrdev/herdr-core) (`hc`).

Download `baya` for your computer from the latest `host-v…`
[release](https://github.com/wianger/baya/releases) (one file, Node
included: `baya-linux-x64`, `baya-linux-arm64`, `baya-darwin-arm64`,
`baya-darwin-x64` or `baya-win32-x64.exe`), put it on your PATH as `baya`
(`chmod +x` it on Linux and macOS), and check the setup. `baya update`
keeps it current later.

```powershell
baya doctor
```

To build the single-file binary yourself instead (Node.js 26 and pnpm 11 or newer; Node.js 24.7+ to run from source — earlier 24.x lacks ML-KEM):

```powershell
cd host
pnpm install --ignore-scripts
pnpm build:binary      # build/bin/baya-<platform>-<arch>
```

Or run it from source with Node: `pnpm build`, then `pnpm add --global .`.

Phones reach the computer over Tailscale, with nothing in between. Publish
the host once with `tailscale serve` (`baya doctor` prints the exact command;
from WSL, run it on Windows):

```powershell
tailscale serve --bg --set-path /baya-pair/windows http://127.0.0.1:7481/baya-pair/windows
```

Set up an agent (see [Agents](#agents)), then start Baya. The first time, it
prints a pairing code; scan it with the app and you are done:

```powershell
baya
```

Start sessions from the app (pick a folder and an agent), or from the
computer with `baya open <folder>`.

Three ways to pair, all equally secure:

- **Scan** the QR code it prints.
- **Tailscale name**: run `baya pair` on the computer (it opens a ten-minute
  pairing window), tap *Use Tailscale* in the app and type the computer's
  name. The host answers only devices of the same Tailscale account, and only
  while that window is open. A Windows and a WSL Baya on one computer both
  appear, and the app stays connected to both.
- **Link**: tap the `baya://pair?…` link on the phone, or paste it.

Manage paired phones. Unpairing takes effect immediately, including for a
stream that is already running:

```powershell
baya devices
baya unpair Pixel
```

Start Baya at login (a Windows scheduled task, a systemd user unit, or a
macOS LaunchAgent; no administrator rights):

```powershell
baya autostart on     # baya autostart off to remove it
```

The host stores its state in `%USERPROFILE%\.baya` (or `$BAYA_HOME` when set).

## Agents

The Host starts these desktop CLIs in the session's folder. Configure the
matching Baya ID and an ACP command so Baya can discover settings and earlier
conversations where the adapter supports them. Other ACP commands can be
configured for discovery. Starting a Baya chat requires a supported herdr agent.

| Baya ID | Desktop CLI | ACP command for discovery |
|---|---|---|
| `claude` | `claude` | `claude-agent-acp` |
| `codex` | `codex` | `codex-acp` |
| `pi` | `pi` | `pi-acp` |
| `deepseek` | `dsh-tui` | `dsh --profile acp` |
| `agy` | `agy` | `agy acp` |

```sh
# Adapters that drive the CLIs you already have:
npm i -g @agentclientprotocol/claude-agent-acp @agentclientprotocol/codex-acp pi-acp
baya agents add claude --name "Claude Code" -- CLAUDE_CODE_EXECUTABLE=$(which claude) claude-agent-acp
baya agents add codex --name Codex -- CODEX_PATH=$(which codex) codex-acp
baya agents add pi --name Pi -- pi-acp
baya agents add deepseek --name DeepSeek -- dsh --profile acp
baya agents add agy --name Antigravity -- agy acp
baya agents                  # list them; the first is the default
baya agents default codex
```

`claude`, `codex` and `pi` do not speak ACP themselves; each adapter
translates. `dsh` and Antigravity's `agy` speak it natively. `NAME=value` words before the command become the agent's
environment: here they make the adapters run your installed CLIs, with your
sign-in and settings, instead of the copies they bundle.

Each agent signs in the way it normally does on that computer. Settings,
permission cards and conversation history depend on what Baya can read or
control for that agent. Its terminal remains available for the agent's own UI.

## Android

Install `Baya-Android.apk` from the latest `app-v…`
[release](https://github.com/wianger/baya/releases); the app checks there for
updates. The package ID is `dev.wianger.baya`. Building it yourself is
described in [docs/development.md](docs/development.md), releasing in
[docs/releasing.md](docs/releasing.md).

## Remote control

The phone controls a Windows computer's screen through Moonlight's
streaming core, built into the app: the computer runs
[Sunshine](https://github.com/LizardByte/Sunshine), which captures the
screen and encodes it on the GPU; the stream comes over UDP with error
correction and is decoded on the phone in low-latency mode, at 1440p and
up to 120 fps over a direct Tailscale path.

```powershell
baya remote install    # Sunshine, once (Windows asks for admin rights)
baya remote            # ready?
```

Baya sets Sunshine's account itself and pairs each phone without a PIN to
type. On the phone, a computer's overview offers **Remote control**: drag
as on a touchpad (or point directly), pinch to zoom, two fingers to scroll
or right-click, and a keyboard with the keys a desktop needs.

## License

The host is MIT. The Android app is GPL-3.0, because it includes
Moonlight's code (see `app/NOTICE`).

## Security

Every frame between the phone and the computer is end-to-end encrypted with
Noise IK (`Noise_IK_25519_ChaChaPoly_SHA256`, prologue `baya/1`), extended
with a hybrid ML-KEM-768 exchange: mutual authentication with the paired
identities and forward secrecy on both halves, on top of Tailscale's own
encryption, so not even `tailscale serve` can read or forge it. The same
Noise session runs over WebSocket or over BayaQUIC, Baya's own reliable-UDP
transport (no TLS; Noise supplies the keys). See
[PROTOCOL.md](PROTOCOL.md#noise).

`baya update` verifies the release's `SHA256SUMS`; once the release signing
key is provisioned it also verifies `SHA256SUMS.sig` and pins that key, and
an unsigned release is then refused. See [docs/releasing.md](docs/releasing.md).

## Development

See [docs/development.md](docs/development.md) for building and testing both
parts, and [docs/releasing.md](docs/releasing.md) for branches, versions and
releases.
