# wavo

Browse and transcribe WhatsApp voice notes from the terminal.

Lists the most recent voice notes people have sent you across all chats, and
transcribes any of them on demand with whisper.cpp running on Metal. Transcripts
and decrypted audio are cached permanently, so a note stays readable long after
WhatsApp expires the media off its servers.

The list updates on its own as new voice notes land in the bridge store; press
`R` to refresh on demand.

![wavo browsing and transcribing voice notes](docs/screenshot.png)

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
wavo --from "Ana"
wavo --store /path/to/whatsapp-bridge/store
wavo transcribe <chat_jid> <msg_id>   # print one transcript, using the cache
```

By default `wavo` looks for the bridge store at
`~/whatsapp-mcp/whatsapp-bridge/store`; override it with `--store`.

## Keys

| Key | Action |
|---|---|
| `↑` `↓` / scroll | Move |
| Drag in transcript | Select text and copy it |
| `⏎` | Transcribe |
| `r` | Re-transcribe |
| `/` | Filter by sender |
| `y` | Copy transcript |
| `R` | Refresh the list |
| `q` | Quit |

## Building from source

```bash
git clone https://github.com/pdrgds/wavo
cd wavo
cargo build --release
```

The binary is written to `target/release/wavo`. The first build compiles
whisper.cpp (with Metal) and takes a couple of minutes.

## License

[MIT](LICENSE)
