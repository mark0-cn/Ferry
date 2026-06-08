# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project

Ferry is a Windows‑first, local‑first desktop tool: LAN clipboard/file/folder sharing **+** a block‑based SSH terminal **+** LAN remote desktop **+** software KVM. Cargo workspace (`resolver = "3"`, **edition 2024**) with three crates:

- `crates/ferry-core` — the UI‑agnostic engine: protocol, transport, crypto, discovery, clipboard, folder sync, file transfer, screen capture/encode, SSH, KVM, rsync‑style delta.
- `crates/ferry` — system‑tray binary (thin UI over the engine).
- `crates/ferry-gui` — egui/eframe desktop binary (the full app: LAN pages + SSH terminal + remote desktop).

## Build / run / test

```powershell
cargo check -p ferry-gui          # fast iteration loop (~1–8s) — use this while editing
cargo build --release -p ferry-gui  # ship build, SLOW (~2.5–4.5 min; release profile has lto + codegen-units=1)
cargo build --release --workspace   # build both binaries (needed after a protocol bump)

cargo test -p ferry-core          # the bulk of unit tests (crypto, protocol, delta, screen, engine, …)
cargo test -p ferry-gui           # GUI-side unit tests (e.g. terminal::safety, completion spec)
cargo test -p ferry-core <name>   # run a single test by name substring
cargo clippy --workspace
```

- **Always `cargo check` while iterating; only run the release build to ship.** The release build is minutes long.
- **Kill the running `.exe` before a release build** — Windows holds a file lock on `ferry-gui.exe` / `ferry.exe` and the build fails to link otherwise:
  `Get-Process ferry-gui,ferry -ErrorAction SilentlyContinue | Stop-Process -Force`
- Run **only one** of the two binaries per machine — they share the engine and would otherwise fight over the TCP port.

## Hard constraints (read before adding dependencies or Win32 calls)

- **Offline builds.** Assume `cargo` cannot reach the network. Adding a new crate dependency usually fails because it isn't cached. Prefer crates already in `Cargo.lock`. To call a **new Win32 API**, add a *feature* to the existing `windows` crate (it ships all of Win32, no download) rather than pulling a new crate. Example precedent: H.264 was implemented with `Win32_Media_MediaFoundation` instead of an external codec crate; chunk compression uses `flate2` (pure‑Rust `miniz_oxide`, already cached) instead of `zstd` (not cached + needs a C toolchain).
- **`russh` must use the `ring` backend** (`default-features = false, features = ["ring", …]`). `aws-lc-rs` (russh's default) does not build on Windows here. Don't change this.
- **Edition 2024 gotcha:** `unsafe fn` bodies are *not* implicit unsafe contexts — unsafe operations inside an `unsafe fn` still need an inner `unsafe { … }` block.
- **No "Warp" / "MobaXterm" branding** anywhere in code or docs (it was deliberately scrubbed). Use neutral terms ("block view", "command blocks").

## Architecture (the big picture)

**One engine, two frontends.** `ferry-core::engine::start(config) -> (EngineHandle, EngineEvents)` spins up a Tokio runtime. The UI sends `EngineCommand`s via `EngineHandle` and drains `EngineEvent`s from `EngineEvents` (a **crossbeam** channel) every frame. This command/event seam is the entire contract between UI and logic — both `ferry` and `ferry-gui` are just different renderers of the same engine. When changing engine behavior, think in terms of new `EngineCommand`/`EngineEvent` variants, not direct calls.

**Wire protocol.** `protocol.rs` defines a single `Message` enum — the whole wire contract (clipboard / file / sync / KVM / screen variants). `transport.rs` frames every message as `postcard` (compact binary) → **XChaCha20‑Poly1305** seal (`crypto.rs`, key = BLAKE3‑KDF of the pairing code) → 4‑byte big‑endian length prefix. `PROTOCOL_VERSION` is checked on connect: **bump it whenever the wire format changes, and rebuild the whole workspace so both binaries match** (mismatched peers refuse to connect).

**Engine internals** (`crates/ferry-core/src/engine/`): `mod.rs` holds the run loop, command dispatch, connection/handshake, `EngineHandle`/`Shared` state, and util helpers; the per‑connection inbound message loop and feature handlers are split into `dispatch.rs` (the big `Message` match), `recv.rs` (inbound files/sync), `sync.rs` (folder‑sync index/push + delta + outbound send), `drag.rs` (KVM file drag), and `media.rs` (screen capture loop + H.264 decode loop + chunk (de)compression). Free helper fns are `pub(in crate::engine)` so they're callable across these submodules.

**Discovery & topology.** mDNS (`discovery.rs`) advertise/browse forms a P2P mesh — no server. Devices in the same "room" (pairing code) auto‑connect; unknown devices are gated behind a trust prompt (TOFU) and remembered in `config.toml`.

**SSH terminal** (`ferry-gui/src/terminal/`, a module tree). `mod.rs` is the core (`TerminalManager` + `Session` + the `ui()` entry + completion engine + structs); feature areas are split out: `sessions.rs` (saved‑session sidebar + connect/new‑session form), `sftp.rs` (SFTP browser), `blocks.rs` (command‑block view + block input bar), `ai_agent.rs` (AI command bar + agent loop + Active‑AI), `windows.rs` (modal dialogs incl. the destructive‑command confirm), `spec.rs` (Fig‑style completion specs), `safety.rs` (destructive‑command detection + secret redaction + password‑prompt detection), `helpers.rs` (free fns: sixel, OSC/stream parsing, selection, …). Backend SSH/SFTP/tunnels are in `ferry-core/src/ssh.rs`; terminals render from a `vt100` parser fed by the ssh byte stream. `ferry-gui/src/ai.rs` is the multi‑vendor AI client (Anthropic + OpenAI‑compatible).

**Remote desktop & KVM** (Windows‑specific). Screen capture (`screen.rs`: DXGI Desktop Duplication, GDI fallback) runs on a **dedicated `std::thread`** because COM objects aren't `Send` and `AcquireNextFrame` blocks; it streams JPEG tiles (batched, diffed) or H.264 (`screen_h264.rs`, Media Foundation). Input injection (`kvm/`, Win32 `SendInput`) is **gated on the host actively streaming** its screen — never inject otherwise.

## Security model (where the sensitive bits live)

- Pairing code → BLAKE3 KDF → XChaCha20‑Poly1305 for all LAN traffic; file transfers BLAKE3‑verified end‑to‑end.
- SSH passwords/passphrases and AI keys are **Windows DPAPI‑encrypted** at rest (`ssh::load_*`/`save_*`) — never written in plaintext. SSH host keys are pinned in `known_hosts` (TOFU).
- Terminal guardrails (`terminal/safety.rs`): destructive commands route through a confirm dialog via `dispatch_command` (so no execution path bypasses it); text is secret‑redacted before going to the AI; detected password prompts switch the block input to a masked field (not echoed, not in history).
