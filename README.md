# wavo

Browse and transcribe WhatsApp voice notes from the terminal.

Lists the most recent voice notes people have sent you across all chats, and
transcribes any of them on demand with whisper.cpp running on Metal. Transcripts
and decrypted audio are cached permanently, so a note stays readable long after
WhatsApp expires the media off its servers.

## Requirements

- The [whatsapp-mcp](https://github.com/verygoodplugins/whatsapp-mcp) Go bridge,
  running and logged in. `wavo` reads its SQLite store read-only and never
  writes to it.
- `ffmpeg` on PATH.
- A GGML whisper model, offered as a download on first run.

## Usage

```bash
wavo                  # 50 most recent received voice notes
wavo --limit 200
wavo --lang auto      # default: pt
wavo --from "Bruno"
```

## Keys

| Key | Action |
|---|---|
| `↑` `↓` | Move |
| `⏎` | Transcribe |
| `r` | Re-transcribe |
| `/` | Filter by sender |
| `y` | Copy transcript |
| `q` | Quit |
