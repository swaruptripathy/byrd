# Security Policy

Byrd handles live microphone audio, LLM API credentials, personal SQLite memory, and external MCP tool execution. Follow these baseline safeguards when self-hosting:

1. **Always set `AUTH_TOKEN` in `server/.env`** before connecting real API keys or MCP servers (`openssl rand -hex 24`). Leaving `AUTH_TOKEN` empty allows any client on your local network to connect.
2. **Keep API keys on the server only.** The watch client never stores LLM, STT, TTS, or MCP credentials.
3. **Prefer private networks or TLS.** For access outside your home Wi-Fi, tunnel over **Tailscale** / WireGuard or terminate TLS (`wss://`) via a reverse proxy (Caddy/Nginx) rather than exposing plaintext `ws://` to the internet.
4. **Sandbox powerful MCP servers.** Run browser-automation or shell MCP servers inside isolated containers with least-privilege credentials, and keep their `risk` set to `"medium"` or `"high"` so the watch requires 1-tap approval before execution.
5. **Log sensitivity.** Utterances and model replies are logged at `DEBUG` level only; keep `RUST_LOG=wrist_agent_server=info` in normal use.

To report a security vulnerability, please open a private security advisory on the repository rather than a public issue.
