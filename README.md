<div align="center">

<img src="assets/valkyriessh-banner.jpg" alt="ValkyrieSSH" width="860">

# ⚔️ ValkyrieSSH

### Every server you manage, in one window. Dashboard, terminal, SFTP, snippets.

> **About:** **ValkyrieSSH** is an actively maintained Rust + Tauri SSH client and server manager derived from [OmnySSH](https://github.com/timhartmann7/omnyssh) by Tim Hartmann (Apache-2.0), expanded with **split-pane terminal workspaces**, **reconnect + `tmux` reattachment**, **Docker/Podman & systemd/journal management**, **SFTP transfer queue & recursive hash-verified directory sync**, **live NVIDIA GPU/VRAM telemetry & historical metric charts/alerts**, **production host safeguards**, **explicit SSH host-key verification**, **an encrypted credential vault**, **optional end-to-end encrypted cloud config sync (Local / WebDAV)**, **local & dynamic (SOCKS5) port forwarding**, **multi-address failover**, **portable mode**, **i18n (EN / 中文)**, an **opt-in AI troubleshooting assistant with secret redaction**, **OSC 52 clipboard support**, and Windows polish.

<img src="assets/valkyriessh-gui-preview.jpg" alt="ValkyrieSSH Desktop Dashboard" width="900">

[![Downloads](https://img.shields.io/github/downloads/mwbreur/ValkyrieSSH/total?label=total%20installs&color=2ea44f)](https://github.com/mwbreur/ValkyrieSSH/releases)
[![Latest release](https://img.shields.io/github/v/release/mwbreur/ValkyrieSSH?label=latest)](https://github.com/mwbreur/ValkyrieSSH/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Build](https://img.shields.io/github/actions/workflow/status/mwbreur/ValkyrieSSH/release.yml)](https://github.com/mwbreur/ValkyrieSSH/actions)

**[Install](#install)** •
**[Features](#what-it-does)** •
**[Security](#security)** •
**[SSH keys](#ssh-key-setup)** •
**[Comparison](#comparison)** •
**[TUI version](#the-tui-version)** •
**[Credits](#credits--upstream)**

</div>

---

## Install

One command on macOS and Linux:

```bash
curl -fsSL https://raw.githubusercontent.com/mwbreur/ValkyrieSSH/main/install.sh | sh
```

The script detects your OS and architecture and installs the latest desktop build — into `/Applications` on macOS, your app menu on Linux. Want the terminal app instead, or both? `curl … | sh -s -- --tui` (or `--both`). Prefer clicking? Grab the file for your platform from [**Releases**](https://github.com/mwbreur/ValkyrieSSH/releases/latest).

**macOS signing note:** Current DMGs are ad-hoc signed and are not notarized with Apple. Gatekeeper may warn or block the first launch. Only proceed with the official release after verifying its published checksum; if macOS blocks it, use the system's **Open Anyway** flow under **System Settings → Privacy & Security**.

| Platform | File |
|----------|------|
| macOS Apple Silicon | `ValkyrieSSH-aarch64-apple-darwin.dmg` |
| macOS Intel | `ValkyrieSSH-x86_64-apple-darwin.dmg` |
| Linux x86_64 | `ValkyrieSSH-x86_64.AppImage` / `.deb` / `.rpm` |
| Windows x86_64 | `ValkyrieSSH-x86_64-setup.exe` |

No account, no login screen, no telemetry. The app opens with an empty dashboard and automatically reads your existing `~/.ssh/config` on macOS/Linux and `%USERPROFILE%\\.ssh\\config` on Windows — hosts behind a bastion (`ProxyJump`) and `LocalForward` / `DynamicForward` tunnels included.

### Package managers

- **Windows (winget, #64):** installer manifest in `packaging/winget/mwbreur.ValkyrieSSH.yaml` (submitted to `microsoft/winget-pkgs#507304`). Once approved: `winget install mwbreur.ValkyrieSSH`, updates via `winget upgrade`.
- **Fedora (COPR, #65):** `packaging/fedora/valkyriessh.spec` builds the GUI from source for COPR (`dnf install valkyriessh-gui`, updates via `dnf upgrade`). See `packaging/fedora/README.md` for the COPR setup and build loop.
- **Nix (#65):** `packaging/flake.nix` packages the Tauri GUI hermetically (the root `flake.nix` covers the TUI): `nix build github:mwbreur/ValkyrieSSH/packaging`.

### Updating
- **Desktop GUI:** Open **Settings → Check for updates** (or click the update banner when it appears) to download the latest installer directly from [Releases](https://github.com/mwbreur/ValkyrieSSH/releases/latest). On Windows, run the new `ValkyrieSSH-x86_64-setup.exe` over your existing install — your hosts, settings, thresholds, and saved tabs are preserved.
- **macOS / Linux script:** Re-run `curl -fsSL https://raw.githubusercontent.com/mwbreur/ValkyrieSSH/main/install.sh | sh` (add `-s -- --tui` for TUI).

---

## What it does

You add a server once. After that it sits on the dashboard as a card with live CPU, RAM and disk, uptime, distro, the top processes eating your CPU, and a badge for what runs on it. One click on `sh` drops you into a real PTY terminal. One click on `files` opens a two panel SFTP browser. Ten servers fit on one screen and refresh on their own.

### Live dashboard, charts, containers & systemd
Cards for every host with CPU, RAM, disk, and **live NVIDIA GPU & VRAM** (`nvidia-smi`) bars, uptime, OS version, top processes, environment/safety badges (`PROD`, `STAGING`, `DEV`, `RO`), and a Docker badge showing how many containers are up. Bars turn yellow, then red, so a sick server is obvious from across the room — and each host card has:
- **Docker & Podman container manager:** Auto-detects Docker or Podman over SSH (no server agent), lists and filters containers (`All`, `Running`, `Stopped`, `Unhealthy`), supports confirmed Start/Stop/Restart, and shows searchable bounded logs.
- **systemd service controls & journal viewer:** Lists `systemctl` services with search and a **Failed only** filter, supports confirmed Start/Stop/Restart, and opens a severity-filtered bounded `journalctl` log viewer.
- **Per-host alert thresholds & Ignore toggles** (so an AI server intentionally holding 94% VRAM doesn't stay red).
- **Historical metric charts (`1h` / `24h` / `7d`) & desktop alerts** with min/avg/max summaries, threshold bands, hysteresis, cooldown, recovery notifications, per-host mute, and a local alert history — zero telemetry or cloud upload.
- **Flexible fleet organization:** clickable tag filter chips, **Online only** filter, hide/unhide individual hosts, host rename, multi-address IP failover (`addresses` fallback on connect errors), sorting, and drag-and-drop card ordering.

### Split-pane terminals, reconnect & `tmux`
Full GPU-accelerated (WebGL with automatic DOM fallback) PTY sessions with:
- **Split-pane workspaces:** switch seamlessly between **1×1**, **1×2 (side-by-side)**, **2×1 (stacked)**, and **2×2 (grid)** layouts without dropping or reconnecting active sessions, with drag-to-resize dividers, per-pane host/tab pickers, and an opt-in **Broadcast input** toggle (off by default, with a prominent status banner when active).
- **Reconnect & optional `tmux` reattachment:** disconnected, failed, or restored tabs stay readable and offer one-click **Reconnect** or **Reconnect + tmux** (safely attaching or creating a named `tmux` session). You can also set a **Default tmux session** per host in the Host Editor so terminals attach automatically and survive app restarts. Terminal tabs restore across restarts in a disconnected state and never silently auto-connect.
- **OSC 52 clipboard support:** remote TUI apps over SSH (`tmux`, `vim`/`neovim`, Ariadne, Claude Code, Codex) can copy directly to your local clipboard.
- **Custom typography, tab protection & flow control:** pick any installed monospace font family & size with live reflow across all open tabs, enable optional **Confirm before closing tabs**, configure per-host **Remote command** / **Force TTY**, and stay responsive under heavy output bursts via bounded frame coalescing.

### Two panel SFTP, transfer queue & directory sync
Local on the left, remote on the right. Tick the files and folders you want and move them across, or drag them from one side to the other, or straight from your file manager onto the server. Watch transfer progress in the **global transfer queue** with automatic bounded retry, cancel transfers or recursive deletions, select many items at once, and see when each file was last changed. Use **Sync** for a **previewable recursive one-way directory comparison** (`Local → Remote` or `Remote → Local`) with optional SHA-256 hash comparison, grouped into `New`, `Changed`, `Unchanged`, and `Target only` — target-only files are never deleted by default, and overwriting changed files requires explicit confirmation. Downloads are hardened against symlink and parent-directory TOCTOU races (`openat`/`mkdirat` + `O_NOFOLLOW` on Unix, symlink component & post-open metadata verification on Windows). Open remote files in the built-in editor and save changes back to the server. Nobody remembers `scp -r` syntax anyway.

### Snippets & production safeguards
Save the commands you paste every week. Pick a snippet, tick the hosts to send it to, and run it across all of them at once with parameter substitution (`sudo systemctl restart {{service}}`). Output streams back **live** with a stop control, so a long fan-out never leaves you guessing. Mark sensitive servers as **Production** or **Read-only** — read-only hosts block automated snippet execution, and any run targeting production hosts requires explicit confirmation listing the exact production targets (enforced in the Rust backend as well as the UI).

### Local & dynamic port forwarding (`ssh -L` and `ssh -D`)
Declare `LocalForward` and `DynamicForward` in `~/.ssh/config`, `hosts.toml`, or the host editor and the tunnels come up with the connection. Each `DynamicForward` port serves a local **SOCKS5 proxy** on `127.0.0.1` — point any app at it, `ssh -D` style — with every CONNECT riding its own `direct-tcpip` channel through the SSH connection and the server resolving the target. Multiple lines accumulate like in OpenSSH, ports persist in `hosts.toml`, proxies bind before the first dial and stop when the connection closes.

### Security
- **Explicit SSH host-key verification:** Unknown host keys are never accepted silently. Before authentication proceeds, both GUI and TUI pause and display the host, key algorithm, and SHA-256 fingerprint so you can **Trust & Save**, **Trust Once** (session-only), or **Cancel**. Changed host keys remain a strict hard failure.
- **Encrypted credential vault:** Host passwords never live in `hosts.toml` — saving hosts scrubs any legacy plaintext from disk. Secrets sit in an AES-256-GCM encrypted blob keyed by your master password (argon2id KDF at OWASP-recommended parameters, fresh nonce per save), stored locally only. A wrong master is indistinguishable from corruption; no keyring, no cloud, no telemetry.
- **Private config files:** Local host/snippet/app config files are written atomically with owner-only permissions (`0700` dir / `0600` file, `O_NOFOLLOW`) from creation time.
- **Hardened desktop webview:** Ships with a restrictive Content Security Policy (CSP) and zero remote telemetry.

### Optional AI troubleshooting assistant
Disabled by default — nothing is downloaded, started, or sent anywhere until you turn it on. Point it at a **keyless OpenAI-compatible endpoint** you run yourself (loopback HTTP for local models; HTTPS for remote endpoints), and it helps explain SSH configuration problems, key setup, and connection errors. It never changes settings on its own, connects to hosts, or executes commands. It can propose allowlisted settings changes as a reviewable diff; nothing is applied unless you approve that specific change in the UI. A privacy guard scrubs recognized secrets from your text **before** anything can enter a prompt, user-provided content is treated as untrusted data (prompt-injection posture), and every network call happens only inside an explicitly invoked request to the endpoint you configured — no bundled model, no background pollers.

### Search everything
Hit ⌘K and start typing. Every host you have, plus every session already open. Enter drops you into a terminal on the host you picked, or back into the session you left.

### Streamer mode
Swaps every real IP on screen for a fake one. Record a demo or share your screen without leaking client infrastructure.

### Light/dark themes & i18n
Both light and dark themes ship in the app (switch from the sidebar), along with built-in **English / Simplified Chinese (`zh-CN`)** language switching in Settings.

### Optional encrypted cloud config sync
Disabled by default. Sync selected manually added host records (passwords excluded), UI/confirmation preferences, and vault reference names across machines using a **Local folder** or **WebDAV** backend (HTTPS required for remote endpoints). **Snippets, vault secrets, and master passwords are not synced.** Payloads are sealed client-side as opaque AES-256-GCM envelopes before leaving your machine. Choose which entry categories to sync in Settings; optional background sync only pushes selected entries, while pulls always remain preview-and-confirm.

The desktop app's Settings also exposes locally encrypted restore points created after successful pushes. Review a generation's contents before restoring; overwrites and removals require explicit confirmation.

### Connection diagnostics
Use **Test connection** on a host to run user-triggered DNS, TCP, SSH handshake, host-key, and authentication checks with actionable failure hints. The TUI also supports `valkyriessh --diagnose HOST` for a redacted one-shot report. Diagnostics do not run continuously or send telemetry.

### Small
Around 130 MB of RAM with several sessions open, on a 20 MB download. Termius on the same machine, doing nothing, sat at 649 MB across nine processes. Full numbers in the [comparison](#comparison).

### Portable mode (USB installs)
Drop an empty marker file — `VSK-PORTRABLE.txt` or `Portable.dat` — next to the executable and ValkyrieSSH runs portable: all settings and state (`config.toml`, `hosts.toml`, `snippets.toml`, `vault.bin` and the rolling log) are stored beside the binary instead of in the platform config directories, so a USB stick carries your whole setup. Without the marker, nothing changes — files stay where they always were.

---

## SSH key setup

Password auth on a fresh VPS is the thing you always mean to fix and never do. ValkyrieSSH does it in one click.

Pick a host you added yourself that has no key configured, hit **Set up SSH key**, and the app generates an Ed25519 key, appends the public half to `authorized_keys`, and switches the host over to key auth. It then opens a fresh connection with the new key to prove the key works, and only after that does it turn password login off. There is no confirmation step in between: starting the flow means going through with it.

Before touching `sshd_config` it saves a backup on the server. If any step fails, it restores the backup and leaves your access exactly as it was. Your private key never leaves your machine, and nothing gets sent anywhere except the server you chose.

The code lives in [`crates/valkyriessh-core/src/ssh/key_setup.rs`](crates/valkyriessh-core/src/ssh/key_setup.rs). Read it before you point this at production. That is the whole point of shipping it open source.

Keys with a passphrase work too. When a key is encrypted, ValkyrieSSH asks for its passphrase once and keeps it in memory until you quit; it is never written to disk. On macOS and Linux a key already loaded in `ssh-agent` is used without asking; on Windows the OpenSSH Authentication Agent and Pageant are supported too. The host **Password** field is the server login password, not a key passphrase — store it in the encrypted vault (above), which never writes plaintext to disk.

Certificate-based identities work as well: set `CertificateFile` per host (in `~/.ssh/config`, `hosts.toml`, or the Add/Edit form's **Certificate File** field) and an OpenSSH user certificate — including `<identity>-cert.pub` discovered automatically beside the identity — rides the publickey handshake instead of the bare key. Servers that demand keyboard-interactive challenges are answered in-app as well, with prompts in both GUI and TUI.

### Windows `.ssh/config` & passwordless setup

ValkyrieSSH automatically reads **`%USERPROFILE%\\.ssh\\config`** on Windows (for example, `C:\\Users\\<you>\\.ssh\\config`) at startup — never writing to it — and imports every `Host` entry along with `HostName`, `User`, `Port`, `IdentityFile`, `LocalForward`, and `ProxyJump`.

Coming from PuTTY? Export your saved sessions (Session → Saved Sessions → Export) as a `.reg` file and use the Dashboard's **Import PuTTY** action to preview and adopt them as hosts. PuTTY `.ppk` identity files are supported too — an encrypted one prompts for its passphrase once, in memory.

To set up a passwordless entry on Windows:

1. **Generate an Ed25519 key pair** in PowerShell (press Enter to leave the passphrase empty for fully passwordless login, or set one if preferred):
   ```powershell
   ssh-keygen -t ed25519 -f "$env:USERPROFILE\.ssh\id_ed25519"
   ```
2. **Copy the public key to your Linux host** (replace `user@192.168.10.25` with your server):
   ```powershell
   Get-Content "$env:USERPROFILE\.ssh\id_ed25519.pub" | ssh user@192.168.10.25 "mkdir -p ~/.ssh && chmod 700 ~/.ssh && cat >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys"
   ```
3. **Add the host to `%USERPROFILE%\.ssh\config`**:
   ```sshconfig
   Host gpu-node-01
       HostName 192.168.10.25
       User alex
       IdentityFile ~/.ssh/id_ed25519
       LocalForward 127.0.0.1:8080 127.0.0.1:8080
       ServerAliveInterval 30
   ```
4. **Refresh or reopen ValkyrieSSH** — `gpu-node-01` appears automatically on your Dashboard and connects passwordlessly using your key (with any `LocalForward` tunnels ready to toggle).

---

## Comparison

Memory and CPU measured on an M4 Mac with both apps open and idle.

| | ValkyrieSSH | Termius | tmux + ssh |
|---|---|---|---|
| RAM at idle | ~130 MB | ~649 MB | tiny |
| Processes | 4 | 9 | 1 |
| Live metrics dashboard | ✅ | ✅ | ❌ |
| Two panel SFTP | ✅ | ✅ | ❌ |
| Snippets and broadcast | ✅ | ✅ | ❌ |
| One click key setup | ✅ | ❌ | ❌ |
| Account required | ❌ | ✅ | ❌ |
| Telemetry | ❌ | ✅ | ❌ |
| Open source | ✅ | ❌ | ✅ |
| Price | free | 💰 | free |

tmux stays in the table because it is what most of us actually use. It wins on weight and loses on everything visual.

---

## The TUI version

ValkyrieSSH started in the terminal, and the TUI is still here, still maintained, still gets releases.

<img src="assets/valkyriessh-tui-preview.jpg" alt="ValkyrieSSH TUI Terminal Dashboard" width="900">

Same engine underneath: the repo is a cargo workspace where `crates/valkyriessh-core` holds the logic and the frontends sit on top. Dashboard, SFTP, snippets, multi session tabs, fuzzy search, plus four themes (`default`, `dracula`, `nord`, `gruvbox`) and remappable keys in `config.toml`.

```bash
# Quick install (macOS & Linux prebuilt TUI binary)
curl -fsSL https://raw.githubusercontent.com/mwbreur/ValkyrieSSH/main/install.sh | sh -s -- --tui

# Or build & install directly from source via Cargo
cargo install --git https://github.com/mwbreur/ValkyrieSSH.git valkyriessh
```

Then run `valkyriessh`. Press `a` to add a host, `/` to search, `g` to group by tag, `?` for help, `Shift+K` to set up keys on the selected host.

Prebuilt TUI binaries for Linux, macOS, Windows and Termux live on the [Releases](https://github.com/mwbreur/ValkyrieSSH/releases) page under the `valkyriessh-*` files. Config sits in `~/.config/valkyriessh/` on Linux, `~/Library/Application Support/valkyriessh/` on macOS, `%APPDATA%\valkyriessh\` on Windows. Your `~/.ssh/config` is read at startup and never written to.

Full options, keybindings and config examples: `man valkyriessh`.

---

## Troubleshooting

**macOS: hosts on your network fail with "No route to host".** macOS lets an app reach devices on the local network only once you allow it. Turn ValkyrieSSH on in System Settings → Privacy & Security → Local Network (off and on again if it already is), then reopen the app. For `valkyriessh`, the terminal app it runs in needs the same permission; Apple's Terminal has it already.

**Synology: the terminal ends with "Permission denied, please try again." right after the password.** DSM gives a shell only to members of the administrators group, and only while Control Panel → Terminal & SNMP → Enable SSH service is on. Other accounts can still use SFTP.

**Linux Wayland: titlebar looks foreign (GNOME) or its window buttons do nothing until maximized (KDE Plasma).** Fixed by the tao 0.36+ server-side-decoration update this app builds against — if you still see it, your build predates the fix. The app prints which display backend a launch got (`ValkyrieSSH: running on Wayland (…)`) to stderr; forcing XWayland (`GDK_BACKEND=x11 valkyriessh`) and the WebKit software-rendering switch are covered in [doc/linux-wayland.md](doc/linux-wayland.md).

**GUI terminal: selecting across wrapped lines misjoins text or the highlight drifts after a window resize.** Upstream xterm.js defects (stale wrap flags on resized scrollback, ligature highlight under the WebGL renderer) — reprint the content after resizing, or use a ligature-free terminal font. Findings and workarounds: [doc/wrapped-line-selection.md](doc/wrapped-line-selection.md).

---

## Credits & Upstream

OmnySSH was created by **Tim Hartmann** at **[github.com/timhartmann7/omnyssh](https://github.com/timhartmann7/omnyssh)** under the Apache 2.0 license.

Follow Tim's dev notes, release notes, and benchmarks for the upstream project on Telegram:

### 👉 [**t.me/timhartmanndev**](https://t.me/timhartmanndev)

---

## Contributing

Pull requests welcome. [CONTRIBUTING.md](CONTRIBUTING.md) has the setup, the conventions and the checklist. Open an issue first if you plan something big, so we do not both build it.

Workspace layout:

```
crates/valkyriessh-core   engine, frontend agnostic
crates/valkyriessh        TUI application (binary: valkyriessh)
crates/valkyriessh-gui    Tauri desktop application
```

## License

Apache 2.0. See [LICENSE](LICENSE).

<div align="center">

### ⭐ Star the repo if ValkyrieSSH saved you a terminal tab

[Report a bug](https://github.com/mwbreur/ValkyrieSSH/issues) •
[Request a feature](https://github.com/mwbreur/ValkyrieSSH/issues) •
[Discussions](https://github.com/mwbreur/ValkyrieSSH/discussions)

</div>
