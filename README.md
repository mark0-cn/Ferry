<div align="center">

# Ferry 🦀⛴️

**A local‑first toolkit for the machines you own: share clipboard / files / folders across your LAN, drive a modern SSH terminal, and view & control remote desktops — no cloud, no account, end‑to‑end encrypted.**

[![status](https://img.shields.io/badge/status-alpha-orange.svg)](#project-status)
[![platform](https://img.shields.io/badge/platform-Windows-blue.svg)](#requirements)
[![rust](https://img.shields.io/badge/Rust-edition%202024-orange.svg)](https://www.rust-lang.org)
[![license](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

[Features](#features) · [Install](#install) · [Usage](#usage) · [Configuration](#configuration) · [Architecture](#architecture) · [Security](#security)

📖 **[中文文档 (Chinese README)](README.zh-CN.md)**

</div>

---

Ferry started as a peer‑to‑peer LAN sharer (copy here, paste there; beam files; keep folders in sync) and grew into a small **desktop ops cockpit**: it also ships a **modern, block‑based SSH terminal** and a **LAN remote‑desktop** (screen view + full control). Everything peer‑to‑peer traffic is encrypted with a shared pairing code, new devices must be approved before they connect, and nothing touches the cloud — the one exception is the *optional* AI assistant, which talks only to the provider you configure.

> **Project status:** Alpha, Windows‑first. It builds cleanly and core logic is unit‑tested, but it has **not** been hardened in the field. Use it between machines you control. See [Project status](#project-status).

<!-- Add a screenshot at docs/screenshot.png and uncomment:
![Ferry GUI](docs/screenshot.png)
-->

## Features

### 🔗 LAN sharing
- **Zero‑config discovery** — finds other Ferry devices via mDNS, forms a P2P mesh, auto‑reconnects. No central server.
- **End‑to‑end encryption** — the pairing code is stretched with a BLAKE3 KDF and every message is sealed with XChaCha20‑Poly1305 (random nonce per message).
- **Device trust (TOFU)** — unknown devices must be approved on first connect; trusted devices are remembered.
- **Clipboard sync** — text and images, both ways, with a **history** view and one‑click re‑copy.
- **File transfer** — send to peers with live progress, **resume** on reconnect, cancel, and BLAKE3 integrity checks. Chunks are **DEFLATE‑compressed** when it helps.
- **Folder sync** — watches a folder and propagates create / modify / delete (deletes go to the **recycle bin**), with conflict copies, ignore rules, and full reconciliation on connect. Changed files transfer as **rsync‑style deltas** — only the bytes that actually changed cross the wire.
- **Windows niceties** — right‑click **“Send with Ferry”** in Explorer, plus an experimental *copy a file here → paste it there* (clipboard delayed rendering).

### 💻 SSH terminal (modern, block‑based)
- **Saved sessions** (TOML), multi‑tab, split panes, and local shells (PowerShell / CMD / WSL).
- **Auth**: password, key, and keyboard‑interactive (**2FA**). Saved passwords/passphrases are **encrypted at rest with Windows DPAPI** — never plaintext on disk.
- **Host‑key verification (TOFU)** via `known_hosts`; **auto‑reconnect**; **session recording** to a log file.
- **SFTP browser** (left‑panel tab): list / upload / download / mkdir / rename / delete, drag‑to‑upload, progress, follow‑terminal‑cwd.
- **Tunnels**: local `-L`, remote `-R`, dynamic `-D` (SOCKS), **ProxyJump** jump hosts, and **X11 forwarding**.
- **Import** existing sessions from `~/.ssh/config` and **PuTTY**.
- **Command blocks** (via OSC 133 shell integration): each command + output is a card you can rerun, copy, bookmark, or fold.
- **Inline images** (sixel) rendered right in the scrollback.
- **Spec‑driven completions** with descriptions (git / docker / kubectl / cargo / npm / …), fuzzy matching, history, remote `$PATH`, and live dynamic completion (paths / branches / containers / units).
- **AI assistant** *(optional, multi‑vendor)* — Anthropic and any OpenAI‑compatible provider; keys stored via DPAPI. Natural‑language → command, explain‑last‑output, an **agent mode** (run → read → iterate), and **Active AI** that proactively suggests the next command.
- **Safety**: a **destructive‑command confirmation** (rm ‑rf, mkfs, fork bombs, `git push --force`, reading `/etc/shadow`/keys, …) on *every* execution path; **secret redaction** before any text is sent to the AI; and a **masked field** when a `sudo`/passphrase prompt is detected (never echoed, never stored).
- **Themes**, **command palette** (Ctrl+Shift+P), in‑terminal search, snippets/workflows, font zoom, broadcast‑to‑all‑tabs.

### 🖥️ Remote desktop (LAN screen sharing)
- **View + full control** of a peer’s screen: absolute mouse, wheel, keyboard, and Unicode/IME text injection.
- **Codecs**: **H.264** via Windows Media Foundation (hardware‑friendly, great for motion) with automatic fallback to **JPEG tiles** (batched, diffed per 256px tile, solid‑color shortcut).
- **Multi‑monitor** picker, **quality presets** (低/中/高) plus fine fps / quality / resolution controls.
- **Idle‑efficient capture** via DXGI Desktop Duplication (no CPU when the screen isn’t changing); GDI fallback.
- Control is **gated on the host actively streaming** its screen — no silent input injection.

### 🖱️ Cross‑device mouse & keyboard (KVM, experimental)
- A software **KVM** (Synergy‑style): push the cursor past a screen edge to control the other PC, keyboard included; move your local mouse to grab control back. Peer‑to‑peer — either side can take over. Includes cross‑screen file drag.

### Everywhere
- **Two front‑ends** — a lightweight **system‑tray** app and a **desktop GUI** (egui).
- **File logging** — rolling logs on disk for painless troubleshooting.

## Requirements

- **Windows 10/11** (primary target; the code leans on cross‑platform crates but is only tested on Windows, and remote desktop / KVM use Win32 APIs).
- **Rust 1.85+** (edition 2024) with the **MSVC** toolchain.

## Install

Build from source:

```powershell
git clone https://github.com/<you>/ferry.git
cd ferry
cargo build --release
```

Binaries land in `target/release/`:

| Binary          | What it is                          |
|-----------------|-------------------------------------|
| `ferry-gui.exe` | Desktop GUI (recommended)           |
| `ferry.exe`     | Background system‑tray app          |

Or run directly during development:

```powershell
cargo run -p ferry-gui     # GUI
cargo run -p ferry         # tray-only
```

> Run **one** of the two per machine — they share the same engine and would otherwise fight over the network port. The SSH terminal and remote‑desktop UIs live in the GUI.

## Usage

### Quick start (two machines)

1. Put both computers on the **same LAN** and run Ferry on each.
2. The **first time** they meet, each shows a **“trust this device?”** prompt — click **Trust**. (You may also need to allow Ferry through the Windows Firewall.)
3. Make sure both use the **same pairing code** (default `ferry`; change it in **Settings**).
4. Copy text/an image on A → paste on B. Send a file from **Send files**. Done.

> Both peers must run the **same Ferry build** — the wire protocol is versioned and mismatched versions refuse to connect.

### Clipboard & files
Copying text or an image syncs automatically to trusted peers; the **Clipboard** tab keeps history with one‑click re‑copy. **Send files** picks files and sends them with progress + cancel; received files get a **“Show in folder”** action. Or **right‑click → “Send with Ferry”** from Explorer.

### Folder sync
Set a **sync folder** (Settings / `sync_dir`). Ferry keeps it in sync with peers: new/changed files propagate (changed files as **deltas**), deletions go to the other side’s **recycle bin**, and simultaneous edits are preserved as `name.冲突-<device>.ext`. Ignore patterns live in `sync_excludes`.

### SSH terminal
Open the **SSH 终端** page. Create a session (host / user / auth) and connect, or import from `~/.ssh/config` / PuTTY. The left panel toggles between **会话** (sessions) and **文件** (SFTP) tabs. Switch a tab between the classic **终端** view and the **块视图** (command blocks). Type `?…` (or `？…`) in the block input to ask the AI to generate a command; configure providers/keys and toggle **Active AI** / **redaction** in the ✨AI panel. Destructive commands pop a confirmation; `sudo` prompts switch to a masked field automatically.

### Remote desktop
Open the **远程桌面** page, pick a connected peer, and **▶ 查看**. You get its screen live; click the image to take control (mouse + keyboard). Choose a monitor, a **低/中/高** preset (or fine‑tune fps / quality / clarity), and toggle **H.264**. The peer keeps full control of its own machine and input is only injected while it’s streaming.

### Cross‑device mouse / keyboard (KVM, experimental)
*Windows only.* In **Settings**, tick **Enable KVM** on **both** machines and set each machine’s **peer edge** to the side the other PC sits on. Push the cursor against that edge to cross over (keyboard follows); move the local mouse on the idle PC to seize control back. v1 limits: single monitor, same‑DPI works best, can’t drive UAC/secure‑desktop or exclusive‑fullscreen games.

### Pairing code
The pairing code is the shared secret that lets devices see each other. Change it from the GUI (**Settings**) or tray (**更改配对码…**); both ends must match.

## Configuration

A `config.toml` is created on first run (open it from the GUI/tray). Common keys:

```toml
device_name = "My PC"          # name shown to peers (defaults to hostname)
room         = "ferry"         # pairing code: only matching devices interconnect
port         = 45321           # TCP port (control channel uses port + 1)
clipboard_poll_ms = 400        # clipboard polling interval
download_dir = 'C:\Users\me\Downloads\Ferry'

# sync_dir     = 'C:\Users\me\Documents\FerrySync'   # enable folder sync
# sync_excludes = ["node_modules", ".git", ".tmp"]   # ignore (substring match)
# history_limit = 50                                  # clipboard history entries
# trusted = [...]   # approved devices, written automatically — usually leave alone

# kvm_enabled = false      # share one mouse/keyboard across machines (Windows, experimental)
# kvm_edge     = "Right"   # which screen edge the peer PC is on: Left / Right / Top / Bottom
```

SSH sessions, snippets, AI preferences and host keys are stored separately under the app config dir (SSH passwords/passphrases and AI keys are DPAPI‑encrypted). Logs are written to a rolling file under your local app‑data directory (`…\ferry\ferry\logs\`); open it from **Settings → Open logs**.

## Architecture

A P2P mesh with mDNS discovery — no central server; any device can drop off without affecting the rest. One async engine (`ferry-core`) drives both front‑ends.

```
Device A ──┐     ① Discovery  — mDNS advertise / browse, auto-mesh
Device B ──┼── encrypted TCP   ② Session    — same pairing code = one "room", trusted devices
Device C ──┘                   ③ Channels   — control (small msgs) + bulk (files / screen tiles / H.264)
```

- **Transport** — each message is `postcard` (compact binary) → **XChaCha20‑Poly1305** sealed → length‑prefixed. The wire protocol is versioned; peers must match.
- **Engine** (`ferry-core/src/engine/`) — a command/event core (`EngineCommand` / `EngineEvent`) with per‑peer handles; split into `dispatch` (message loop), `recv`, `sync`, `drag`, and `media` (screen capture + H.264 decode).
- **Remote desktop** — DXGI/GDI capture on a dedicated thread; tile‑diff + JPEG, or Media Foundation H.264; viewer decodes and composites.
- **SSH** — `russh` (ring backend) + `russh-sftp`; terminals rendered from a `vt100` parser; the GUI terminal is a `terminal/` module tree (sessions, sftp, ai_agent, command blocks, completion specs, safety, …).

```
ferry/
├─ crates/
│  ├─ ferry-core/   # protocol · discovery · transport · crypto · clipboard · engine · screen · ssh · kvm · delta
│  ├─ ferry/        # system-tray binary
│  └─ ferry-gui/    # egui desktop binary (LAN pages + SSH terminal + remote desktop)
└─ Cargo.toml       # workspace
```

## Security

- Devices join a **room** via a shared **pairing code**, run through a **BLAKE3 KDF** to a 32‑byte key; all LAN traffic is sealed with **XChaCha20‑Poly1305**.
- Unknown devices are **gated behind an approval prompt** (TOFU) and remembered once trusted.
- File transfers are integrity‑checked end‑to‑end with **BLAKE3**.
- **SSH**: host keys are pinned (`known_hosts`, TOFU); saved passwords/passphrases and AI keys are encrypted with **Windows DPAPI**, never stored in plaintext.
- **Remote‑desktop input injection is gated** on the host actively streaming its screen.
- **Terminal guardrails**: destructive commands require confirmation, secrets are redacted before going to the AI, and password prompts are masked (not echoed, not logged to history).
- **AI is the only feature that leaves your network**, and only when you enable it — it calls the provider you configure (after secret redaction).

**Known limitations:** the room key is derived directly from the passphrase, so a weak code is brute‑forceable from captured ciphertext — a PAKE (e.g. SPAKE2) is planned. Several Windows integrations are experimental. Treat this as alpha software.

## Project status

Built feature‑first; at an **alpha** stage:

- ✅ Compiles cleanly; core crypto / protocol / path‑safety / delta / completion / safety logic is unit‑tested.
- ⚠️ End‑to‑end behaviour (networking, clipboard, sync, SSH, remote desktop, Explorer integration) is only lightly tested on real hardware.
- 🪟 Windows‑only for now.

### Roadmap

- [x] Clipboard (text + image) sync + history
- [x] File transfer: resume, cancel, progress, backpressure, chunk compression
- [x] Folder sync: delete propagation, conflict copies, excludes, initial reconciliation, **rsync‑style deltas**
- [x] Device trust / approval; tray + GUI; file logging; Explorer “Send with Ferry”
- [x] **SSH terminal**: sessions, SFTP, tunnels, ProxyJump, X11, blocks, AI, completions, safety guards
- [x] **Remote desktop**: view + control, multi‑monitor, JPEG tiles + **H.264**, idle‑efficient DXGI capture
- [x] Cross‑device mouse / keyboard — software KVM (experimental)
- [ ] Manual peer add by IP (for mDNS‑blocked networks)
- [ ] Per‑type sync toggles + pause / do‑not‑disturb
- [ ] Stronger pairing (PAKE) + QR‑code pairing
- [ ] Adaptive remote‑desktop bitrate; in‑session file transfer
- [ ] Installer, app icon, auto‑start, auto‑update
- [ ] macOS / Linux / mobile

## Contributing

Issues and pull requests welcome:

```powershell
cargo build --workspace
cargo test -p ferry-core      # and: cargo test -p ferry-gui
cargo clippy --workspace
```

Please keep changes focused and run `cargo fmt` before submitting.

## License

Licensed under either of

- MIT License ([LICENSE-MIT](LICENSE-MIT))
- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))

at your option. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work shall be dual‑licensed as above, without any additional terms or conditions.

## Acknowledgments

Built with [tokio](https://tokio.rs), [egui / eframe](https://github.com/emilk/egui), [russh](https://github.com/Eugeny/russh) + [russh‑sftp](https://github.com/AspectUnk/russh-sftp), [vt100](https://github.com/doy/vt100-rust), [arboard](https://github.com/1Password/arboard), [mdns‑sd](https://github.com/keepsimple1/mdns-sd), [chacha20poly1305](https://github.com/RustCrypto/AEADs) + [blake3](https://github.com/BLAKE3-team/BLAKE3), [image](https://github.com/image-rs/image), [notify](https://github.com/notify-rs/notify), [windows‑rs](https://github.com/microsoft/windows-rs), and other great crates.
