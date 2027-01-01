<p align="center">
  <img src="assets/byrd-logo.svg" alt="Byrd Logo" width="120" height="120" />
</p>

<h1 align="center">Byrd</h1>

<p align="center">
  <strong>Turn any Android or Wear OS smartwatch into an always-ready AI companion.</strong><br/>
  Worn on your wrist or sitting on your desk — fast speech-to-speech voice, persistent SQLite memory, and 1-tap MCP integrations.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache%202.0-blue.svg" alt="Apache 2.0 License" /></a>
  <a href="https://github.com/swaruptripathy/byrd/actions"><img src="https://github.com/swaruptripathy/byrd/actions/workflows/build.yml/badge.svg" alt="Build Status" /></a>
  <img src="https://img.shields.io/badge/server-Rust-orange.svg" alt="Rust Server" />
  <img src="https://img.shields.io/badge/watch-Kotlin%20API%2028%2B-38BDF8.svg" alt="Kotlin Watch API 28+" />
  <img src="https://img.shields.io/badge/memory-SQLite%20FTS5-34D399.svg" alt="SQLite FTS5" />
</p>

<p align="center">
  <a href="#-5-minute-setup">5-Minute Setup</a> ·
  <a href="#-how-it-works">How It Works</a> ·
  <a href="#-voice--watch-controls">Controls</a> ·
  <a href="#-connecting-apps-mcp">Connect Apps</a> ·
  <a href="#-companion-memory">Memory</a> ·
  <a href="#-roadmap">Roadmap</a>
</p>

---

## Meet the Flock — Nori & Pip

Most AI wearables lock you into proprietary hardware, subscriptions, and closed clouds. **Byrd** breathes new life into smartwatches you already own — even older **1 GB RAM / Wear OS 2 (Android 9)** watches — with **zero Google Play Services**, a **~12 MB RAM Rust server**, and living animated companions you can switch between with a swipe.

<p align="center">
  <img src="assets/watch-nori.png" alt="Nori running on a smartwatch" width="235" />
  &nbsp;&nbsp;&nbsp;&nbsp;
  <img src="assets/watch-pip.png" alt="Pip running on a smartwatch" width="235" />
</p>

<p align="center">
  <strong>Nori</strong> — Calm, warm songbird (<code>"Hey Nori"</code>) &nbsp;·&nbsp; <strong>Pip</strong> — Energetic, upbeat kingfisher (<code>"Hey Pip"</code>)<br/>
  <sub>Swipe left or right on your watch anytime to switch companions, voices, and personalities.</sub>
</p>

### Why Byrd?

| | What you get |
|---|---|
| ⚡ **Real Speech-to-Speech** | Sub-second streaming voice via OpenAI Realtime (`gpt-realtime-2.1-mini`) with instant tap-to-interrupt barge-in — or swap in Ollama / Gemini / OpenRouter / Groq. |
| 🧠 **Memory That Actually Lasts** | Local **SQLite + FTS5** memory with strict token budgets, 5 typed memory classes, automatic expiration for temporary trips, and live forget scrubbing. |
| 📱 **Phone Setup via QR Code** | Never type on a tiny watch keyboard. Swipe down on Nori → scan the QR code with your phone to toggle apps, paste MCP links, or edit memories in real time. |
| 🔌 **1-Tap Connectors & MCP** | Built-in zero-key **Weather** & **Web Search**, 1-tap **macOS Calendar / Mail / Reminders / Notes**, plus **Remote HTTP/SSE** & **Local stdio MCP** servers. |
| 🛡️ **1-Tap Approval on Watch** | Read actions run silently; sending emails, creating events, deleting memories, or running sensitive MCP tools vibrate the watch for explicit **Approve / Deny**. |
| 🪶 **Built for Any Watch** | Pure Kotlin + Android Views (`minSdk 28`, 32-bit & 64-bit safe, zero Google Play Services, no Compose bloat) — runs smoothly even on older 1 GB RAM / Wear OS 2+ smartwatches. |

---

## 🧭 How It Works

```mermaid
flowchart LR
    W["⌚ Smartwatch App\n(Kotlin · API 28+ · Edge VAD)"] <-->|"WebSocket\nPCM Audio + JSON"| S["🦀 Byrd Server\n(Rust · Tokio · Axum)"]
    P["📱 Phone Browser\n(/setup via Watch QR)"] -->|"REST API\nLive Sync"| S
    S <-->|"Realtime S2S / LLM"| AI["🤖 AI Model\n(OpenAI Realtime · Ollama · Gemini)"]
    S <--> DB[("🧠 SQLite + FTS5\nCompanion Memory")]
    S <--> MCP["🔌 Integrations\n(Remote HTTP MCP · Local MCP · Mac Apps)"]
```

- **The watch stays ultra-thin:** It only animates Nori, runs local voice activity detection (VAD), streams audio, and shows approval cards. Your API keys and personal data **never touch the watch**.
- **Your computer (or a \$5 VPS) is your private brain:** Everything runs self-hosted under your `AUTH_TOKEN`.

---

## 🚀 5-Minute Setup

### Step 1 — Start the Rust Server

```bash
git clone https://github.com/swaruptripathy/byrd.git
cd byrd/server
cp .env.example .env
```

Generate a secret `AUTH_TOKEN` (used to secure your watch & phone `/setup` hub):

```bash
# macOS / Linux
openssl rand -hex 24

# Windows (PowerShell)
-join ((1..24) | ForEach-Object { '{0:x2}' -f (Get-Random -Max 256) })
```

Open `server/.env` and set **2 lines** (paste the generated token):

```env
OPENAI_API_KEY=sk-...       # Leave blank for free offline mock mode
AUTH_TOKEN=<your-token>     # Output from the command above
```

Then run the server:

```bash
cargo run --release
```

> **macOS note:** If `cargo` reports an SDK linker error from Xcode Command Line Tools, run `export SDKROOT=$(xcrun --show-sdk-path)` (or pin your installed SDK version) before `cargo run`.

---

### Step 2 — Install the Watch App

Enable **ADB Debugging** (and **Debug over Wi-Fi**) in your watch's Developer Options, then connect:

```bash
adb connect <watch-ip>:5555
```

- **Option A — Easiest (No Android SDK needed):** Download `byrd-watch-debug-apk` from the latest [GitHub Actions Build](https://github.com/swaruptripathy/byrd/actions), unzip, and install:
  ```bash
  adb install -r app-debug.apk
  ```
- **Option B — Build locally (JDK 17 + Android SDK 34 + Gradle 8.7):**
  ```bash
  cd ../watch
  gradle assembleDebug
  adb install -r app/build/outputs/apk/debug/app-debug.apk
  ```

---

### Step 3 — Pair Watch & Open Phone Hub

Push your server address and token to the watch once over ADB (no tiny keyboard typing):

```bash
adb shell am start -n dev.wristagent.watch/.MainActivity \
  --es server_url ws://<your-computer-ip>:8787/ws \
  --es auth_token <your-auth-token>
```

That's it! Nori will appear on your watch. **Swipe down** → tap **Manage on Phone (Scan QR)** to open the Byrd Hub (`http://<your-computer-ip>:8787/setup`) on your phone.

---

## 🎙️ Voice & Watch Controls

| Action / Phrase | What happens |
|---|---|
| **`"Hey Nori, ..."`** / **`"Hey Pip, ..."`** | Hands-free wake + answer for the active companion (with subtle wake chime) |
| **`"Hey Nori"`** / **`"Hey Pip"`** *(pause)* | Companion greets you and listens for 15 seconds for your question |
| **Swipe left / right** | Switch Byrd companions (**Nori ↔ Pip**) with instant voice & personality switch |
| **Tap companion** | Instant manual push-to-talk (or tap while speaking to interrupt) |
| **Swipe down** | Open **Byrd Settings** (status, hands-free toggle, active apps, QR handoff) |
| **`"Bye bye"`** / **`"Bye bye Pip"`** / **`"Go to sleep"`** | Companion says a quick farewell and puts the app to sleep cleanly |

---

## 🔌 Connecting Apps (MCP)

Open **`/setup`** from your phone (via the watch QR code) to manage all integrations with zero code:

1. **Instant Built-ins (Zero Setup):** ☀️ Weather (Open-Meteo), 🌐 Web Search, 🎙️ Voice Notes.
2. **Host Mac Apps (1-Tap, Zero OAuth):** When hosted on macOS, flip **Calendar**, **Reminders**, **Mail**, or **Apple Notes** ON to use accounts already signed into your Mac.
3. **Cloud Apps (Paste 1 MCP Link):** Full **Streamable HTTP / SSE MCP** support — connect **Zapier MCP** (Gmail + Google Calendar + 8,000 apps via 1-click Google sign-in), **Notion**, **Linear**, or **Composio** with a single URL.
4. **Advanced Local MCP (`stdio`):** Expand the Advanced drawer for local `npx` / `uvx` / Python / Rust MCP servers (Filesystem, Playwright Browser, GitHub, custom scripts).

Everything you toggle or connect on your phone **syncs live to Nori immediately**.

---

## 🧠 Companion Memory

Byrd stores personal memory privately on your server in **`server/byrd_memory.db`** (SQLite + FTS5) using strict token budgets so voice turns stay fast and affordable even with thousands of memories:

| Layer | Budget | What it holds |
|---|---|---|
| **Core Identity** | ~250 tokens | Your profile (name, city, occupation) + explicitly pinned facts |
| **Recent & Working Context** | ~200 tokens | Active projects, temporary trips (`expires_at`), and events from the last 14 days |
| **Proactive & Explicit Recall** | ~300 tokens | FTS5 BM25 ranked search across `identity`, `preference`, `relationship`, `episodic`, and `working` memories |

- View, edit, pin/unpin, search, or permanently forget anything from the **🧠 Memory** tab on your phone — or by voice (*"Remember I'm in Berlin for 5 days"*, *"Forget my hotel code"*).
- Forgetting a memory deletes its full version chain from SQLite **and** scrubs it from active conversation history immediately.

---

## ⚙️ Alternative AI Providers

Byrd defaults to **OpenAI Realtime** when `OPENAI_API_KEY` is set. To run **Ollama**, **Gemini**, **OpenRouter**, **Groq**, or **free offline Mock mode**, uncomment the optional settings in [`server/.env.example`](server/.env.example).

---

## 📁 Project Structure

```text
byrd/
├── assets/     # Official Byrd tactile-pixel SVG & PNG brand marks
├── protocol/   # Provider-neutral WebSocket spec (JSON control + raw PCM audio)
├── server/     # Rust agent gateway, Realtime bridge, SQLite FTS5 memory, MCP client & /setup web UI
└── watch/      # Lean Kotlin Android/Wear OS client (API 28+, zero Google Play Services)
```

---

## 🗺️ Roadmap

- [x] Real-time Speech-to-Speech (`openai_realtime`) + wake-word gating + barge-in
- [x] Animated companion (**Nori**) with breathing, blinking, head-cock & live lip-sync
- [x] Embedded Phone Hub (`/setup`) + scannable Watch QR code
- [x] Remote HTTP/SSE MCP + Local stdio MCP + 1-tap macOS connectors
- [x] Persistent SQLite + FTS5 Companion Memory with live forget scrubbing
- [x] Swipe-to-switch Byrd companions (**Nori** & **Pip** live; **Oona** coming next!)
- [ ] **Gemini Live API** as a second native Speech-to-Speech provider
- [ ] One-command **Docker** deploy for 24/7 VPS hosting
- [ ] Optional background memory consolidation & semantic embeddings

---

## 🔒 Security & License

- **Security:** Always set `AUTH_TOKEN` before running on a LAN or connecting real accounts. Never commit `.env`, `integrations.json`, or `byrd_memory.db`. See [SECURITY.md](SECURITY.md).
- **Code License:** [Apache License 2.0](LICENSE) — free for personal, open-source, and commercial use.
- **Brand & Artwork Notice:** The **Byrd**, **Nori**, and **Pip** names, tactile pixel logo, and original 3D character artwork are reserved for the official Byrd project. If you fork Byrd, please use your own project name and artwork.
