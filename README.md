<p align="center">
  <img src="assets/byrd-logo.svg" alt="Byrd Logo" width="128" height="128" />
</p>

<h1 align="center">Byrd</h1>

<p align="center">
  <strong>Open-source, self-hosted AI companion for any Android or Wear OS smartwatch (API 28+)</strong><br/>
  Worn on you or sitting on your desk — powered by Rust, SQLite FTS5 memory, native Speech-to-Speech, and MCP.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache%202.0-blue.svg" alt="Apache 2.0 License" /></a>
  <img src="https://img.shields.io/badge/server-Rust-orange.svg" alt="Rust Server" />
  <img src="https://img.shields.io/badge/watch-Kotlin%20API%2028%2B-38BDF8.svg" alt="Kotlin Watch API 28+" />
  <img src="https://img.shields.io/badge/protocol-MCP%20%2B%20WebSocket-34D399.svg" alt="MCP + WebSocket" />
</p>

---

Byrd gives **any Android or Wear OS smartwatch** — even older 1 GB RAM watches like the OPPO Watch (`OW19W8`) — a second life as an always-ready personal AI agent.

Meet **Nori**, Byrd's flagship animated companion (with **Pip** and **Oona** planned next).

## Highlights

- **Ultra-lightweight Rust + Lean Kotlin:**
  - **Server (`server/`):** Single Rust binary (`tokio` + `axum` + bundled `SQLite` with `FTS5`) — ~10–15 MB idle RAM, zero GC pauses, strict timeouts, instant barge-in cancellation.
  - **Watch (`watch/`):** Pure Kotlin + Android Views (`minSdk = 28`, 32-bit `armeabi-v7a` safe, **zero Google Play Services**, **zero AndroidX/Compose bloat**).
- **Native Speech-to-Speech + Model-Agnostic Fallback:**
  - Runs **OpenAI Realtime** (`gpt-realtime-2.1-mini`) out of the box for sub-second streaming voice, wake-word gating (`"Hey Nori"` / `"Nori"`), and natural follow-ups.
  - Also supports any OpenAI-compatible LLM (`OpenAI`, `Gemini`, `OpenRouter`, `Groq`, `Ollama`) + STT/TTS, plus a zero-key `mock` mode.
- **Persistent SQLite + FTS5 Companion Memory:**
  - Token-budgeted **Core Identity** (~250 tokens), **Recent & Working Context** (~200 tokens), and **BM25 FTS5 Recall** (~300 tokens) across 5 memory types (`identity`, `preference`, `relationship`, `episodic`, `working`) with expiration, versioning, and live forget scrubbing.
- **Muse-Style Phone Hub (`/setup`) + Watch QR Handoff:**
  - Scan a QR code right on your watch to manage **Instant Built-ins** (Weather, Web Search, Voice Notes), **1-Tap Host Mac Apps** (Calendar, Reminders, Mail, Apple Notes), **Cloud MCP Connectors** (Streamable HTTP/SSE — Zapier, Notion, Linear, Composio), **Local stdio MCPs**, and your **Companion Memory** from your phone.
- **Human-in-the-Loop Watch Safety:**
  - Read actions run silently; sensitive actions (sending email, creating calendar events, deleting memories, or write/send MCP tools) vibrate your watch with a **1-tap Approve / Deny** card.

## Repository Layout

```text
byrd/
├── protocol/   # Provider-neutral WebSocket protocol (JSON control + raw PCM audio)
├── server/     # Rust agent gateway, Realtime bridge, SQLite FTS5 memory, MCP client & /setup UI
└── watch/      # Lean Kotlin Android/Wear OS client (API 28+, zero Google Play Services)
```

## Quick Start

### 1. Run the Rust Server (2 lines in `.env`)

```bash
cd server
cp .env.example .env
# Edit .env and set:
#   OPENAI_API_KEY=sk-...
#   AUTH_TOKEN=$(openssl rand -hex 24)
# (Leave OPENAI_API_KEY blank to test audio & approvals in free offline mock mode.)
cargo run --release
```

The server listens on `0.0.0.0:8787`:
- Watch WebSocket: `ws://<your-host-ip>:8787/ws`
- Phone Hub (Connectors & Memory): `http://<your-host-ip>:8787/setup`

### 2. Build & Install the Watch App (Wear OS 2+ / Android 9+)

**Option A — Download from GitHub Actions:**
Download `byrd-watch-debug-apk` from the **Build** workflow and install via ADB:
```bash
adb connect <watch-ip>:5555
adb install -r app-debug.apk
```

**Option B — Build locally:**
```bash
cd watch
gradle assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

### 3. Pair Watch & Open Phone Hub

Send your server URL and token once over ADB (no typing on the watch keyboard):
```bash
adb shell am start -n dev.wristagent.watch/.MainActivity \
  --es server_url ws://<your-host-ip>:8787/ws \
  --es auth_token <your-auth-token>
```

**Watch Controls:**
- **Say `"Hey Nori"` / `"Nori"`** (hands-free) or **tap Nori** to talk; tap while speaking to interrupt immediately.
- **Swipe down** on Nori → open **Byrd Settings** → tap **Manage on Phone (Scan QR)** to configure connectors and memory from your phone.
- **Say `"Go to sleep"` / `"Goodnight"`** to let Nori put the app to sleep cleanly.

## Security

Always set `AUTH_TOKEN` in `server/.env` before exposing the server on a LAN or connecting API keys / MCP servers. Never commit `.env`, `integrations.json`, or `byrd_memory.db`. See [SECURITY.md](SECURITY.md) for details.

## License & Brand Notice

- **Code:** Licensed under the **Apache License 2.0** — see [LICENSE](LICENSE).
- **Brand & Artwork:** The **Byrd** and **Nori** names and original 3D character artwork are reserved for the official Byrd project. If you fork the codebase, please use your own project name and character artwork.
