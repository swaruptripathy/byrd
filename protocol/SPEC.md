# Wrist Agent Wire Protocol (v1)

The watch-to-server protocol runs over a single WebSocket connection (`ws://<host>:8787/ws` or `wss://...`).
It is **provider-neutral** and **Google-free**, designed so any watch client (Wear OS 2+, ColorOS Watch, standalone Android watch, Apple Watch) can talk to any backend runtime.

## Authentication

When `AUTH_TOKEN` is configured on the server, the client must authenticate during the WebSocket HTTP upgrade using either:
- Header: `Authorization: Bearer <AUTH_TOKEN>` (preferred; used by the watch client), or
- Query parameter: `/ws?token=<AUTH_TOKEN>`

Unauthorized connections are rejected with `HTTP 401 Unauthorized` before upgrading.
After connecting, the client **must** send a `hello` message before sending turns or approvals.

## Transport Framing

- **Text frames (UTF-8 JSON):** Control messages, transcripts, status updates, tool progress, and human-in-the-loop approval requests/responses.
- **Binary frames:** Raw `16-bit signed little-endian mono` PCM audio chunks:
  - **Watch → Server:** Microphone audio at `16000 Hz` (~32 KB/s) streamed between `audio_start` and `audio_end` (capped at 1 MiB / ~32 seconds per turn; server emits an `error` notice if truncated).
  - **Server → Watch:** Synthesized assistant speech streamed between `tts_start` and `tts_end` at the exact `sample_rate` announced in `tts_start` (e.g., `24000 Hz` for OpenAI TTS PCM, `16000 Hz` for mock chime).

---

## Watch → Server (Text JSON)

| `type` | Fields | Description |
| :--- | :--- | :--- |
| `hello` | `device_id`, `model`, `sdk_int`, `sample_rate` | Required handshake sent immediately after WebSocket open. |
| `audio_start` | `turn_id` | Starts push-to-talk recording; cancels active turn and purges queued TTS (barge-in). |
| `audio_end` | `turn_id` | Ends recording; triggers STT → Agent → TTS pipeline. |
| `text_input` | `turn_id`, `text` | Optional text command bypassing STT. |
| `cancel` | `turn_id` (optional) | Immediately cancels the active turn and purges queued TTS audio. |
| `approval_decision` | `approval_id`, `approved` (`bool`) | User tapped **Approve** or **Deny** on the watch. |
| `ping` | `ts` | Keepalive heartbeat. |

---

## Server → Watch (Text JSON)

| `type` | Fields | Description |
| :--- | :--- | :--- |
| `state` | `state` (`idle` \| `listening` \| `thinking` \| `speaking` \| `working`), `label` | Updates the watch avatar animation and status caption. |
| `transcript` | `turn_id`, `role` (`user` \| `assistant`), `text` | Display text for user speech or assistant reply. |
| `tts_start` | `turn_id`, `sample_rate` | Watch initializes `AudioTrack` at `sample_rate` for upcoming binary PCM frames. |
| `tts_end` | `turn_id` | End of assistant audio stream. |
| `task_update` | `task_id`, `title`, `step`, `status` (`running` \| `done` \| `failed`) | Status ticker for tool execution. |
| `approval_request` | `approval_id`, `title`, `summary`, `risk` (`medium` \| `high`) | Vibrates the watch and shows a 1-tap **Approve / Deny** overlay. |
| `approval_expired` | `approval_id` | Dismisses a pending approval card if it timed out or was cancelled. |
| `error` | `message` | Non-fatal notice/error shown on the watch without dropping the session. |
| `pong` | `ts` | Heartbeat reply. |
