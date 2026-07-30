# wavo — WhatsApp voice-note browser and transcriber

Status: current
Grounded: 2026-07-30 vs whatsapp-mcp @ e5f1a9a
Scope: a standalone Rust TUI that lists recently received WhatsApp voice notes and transcribes them on demand, with a persistent cache.

## Goals

1. List the most recent **received** voice notes across **all** chats, newest first, in a single flat feed.
2. Resolve sender names correctly, including group senders and contacts whose chat label is wrong.
3. Transcribe a selected voice note on demand, in under 5 seconds for a typical 15-second note, measured once the model is resident (the first transcription of a session additionally pays model load).
4. Never transcribe the same audio twice — cached transcripts appear instantly.
5. Retain decrypted audio permanently, so notes remain transcribable after WhatsApp expires the media off its servers.
6. Depend on no part of the `whatsapp-mcp` Python/MCP layer.

## Non-goals

- Audio playback.
- Sending messages or any write path back into WhatsApp.
- Summarization, translation, or any LLM post-processing of transcripts.
- Media types other than audio (images, video, documents).
- Export formats beyond clipboard copy.
- Multi-model comparison of the same audio.
- Backfilling voice notes older than what the bridge has already recorded.

## Context

`~/whatsapp-mcp` (fork: `verygoodplugins/whatsapp-mcp`) contains two independent components:

- **`whatsapp-bridge/`** — a Go binary using whatsmeow. Holds the WhatsApp device session, receives messages, writes `messages.db` and `whatsapp.db`, and auto-downloads media into `store/<chat_jid>/`. Runs continuously via the LaunchAgent `com.example.whatsapp-bridge`.
- **`whatsapp-mcp-server/`** — a Python MCP server wrapping the bridge's HTTP API for AI consumption.

`wavo` is a human tool, so it uses only the bridge, and only as a **data producer**. It has no code dependency on either component.

Prior art: `~/whatsapp-mcp/tools/wa_transcribe.py` is a working single-shot script (one contact, last audio, no cache) that established two things this design reuses — contact resolution via `whatsmeow_contacts` rather than `chats.name`, and CDN download plus local decryption to bypass the frequently-disconnected bridge websocket.

### Measured baseline

| Fact | Value |
|---|---|
| Received audio messages in `messages.db` | 283 |
| Of those, with `filename`, `url`, and `media_key` populated | 283 (100%) |
| Recent audios already on disk in `store/` | 15 of 15 sampled |
| Voice note format | Ogg / Opus, 48 kHz, mono |
| Opus bitrate range across 12 samples | 2003–2377 bytes/sec |
| Python whisper `large-v3-turbo`, CPU float32, 13.5s note | 13.5s wall (~8s of it model load) |
| `messages.db` journal mode | `delete` (not WAL) |
| Host | Apple M1 Pro, arm64, Metal-capable |

The Python baseline runs with `--fp16 False`, i.e. pure CPU. Routing through whisper.cpp with Metal is the basis of requirement 3.

## Architecture

```
whatsapp-bridge (Go, LaunchAgent)          ← runs continuously, untouched
  ├── writes messages.db, whatsapp.db
  └── auto-downloads media → store/<chat_jid>/*.ogg
              │
              │  opened read-only; never written
              ▼
        ┌─────────────┐
        │    wavo     │  single Rust binary
        └─────────────┘
              │
              ├── own cache: ~/.local/share/wavo/{cache.db, audio/}
              ├── ffmpeg subprocess (Ogg/Opus → 16 kHz mono f32 PCM)
              └── whisper.cpp via whisper-rs, Metal, in-process
```

`wavo` never writes to any file owned by the bridge. Its cache is private and survives a re-clone or wipe of `whatsapp-mcp`.

### Modules

| Module | Responsibility | Boundary |
|---|---|---|
| `wa_store` | Read-only queries against `messages.db` and `whatsapp.db`; the name-resolution ladder | The only module aware the bridge exists |
| `media` | Acquire audio bytes for a voice note through the three-tier ladder; owns HKDF / AES-256-CBC / HMAC | Crypto, HTTP, filesystem paths |
| `cache` | Own SQLite: get/put transcript, get/put audio metadata | No knowledge of WhatsApp or whisper |
| `transcribe` | Owns the loaded whisper model; decode via ffmpeg then transcribe; emits progress | No knowledge of WhatsApp |
| `tui` | ratatui application; orchestrates the others over channels | Consumes the others' interfaces only |

Replacing the transcription engine touches only `transcribe`. An upstream bridge schema change breaks only `wa_store`, which fails loudly at startup.

### Concurrency

No async runtime. whisper-rs is blocking and GPU/CPU-bound, and the CDN fetch is a single blocking HTTP request. One worker thread plus `std::sync::mpsc` carries progress events and results back to the ratatui event loop, which polls the channel each tick. Introducing tokio would add dependency weight for no benefit.

## Design

### Listing

Query `messages.db` for `media_type = 'audio' AND is_from_me = 0`, ordered by `timestamp DESC`, limited (default 50). Each row yields a voice note with `id`, `chat_jid`, `sender`, `timestamp`, `filename`, `file_length`, `url`, `media_key`, `file_sha256`, `file_enc_sha256`.

### Name resolution

The `sender` column is **inconsistent by chat type**:

- Direct chats store a bare phone number: `5521970000001`
- Group chats store a full LID JID: `5521970000002@lid`

`chats.name` is unreliable and must not be trusted as a primary source: chat `5521970000001@s.whatsapp.net` carries the label `5521970000006` — a different number entirely — while the real contact is `Bruno`.

Resolution ladder, applied to the normalized sender JID:

1. Look up `whatsmeow_contacts.their_jid`. Take the first non-empty of `full_name`, `push_name`, `business_name`, `first_name`.
2. On miss, cross-map through `whatsmeow_lid_map` (`lid` ↔ `pn`) and retry step 1 with the alternate JID form.
3. On miss, fall back to `chats.name`.
4. On miss, display the raw phone number.

Both verified cases (`Bruno`, `Ana Ferreira`) have an empty `full_name` and a populated `push_name`, so the ordering within step 1 is load-bearing.

Group rows display as `<sender> · <group name>`; direct rows display the sender alone.

### Duration display

Decoding all 283 files at startup is too slow. The list shows an estimate of `file_length / 2250` seconds, prefixed with `~`, derived from the measured 2003–2377 bytes/sec range (worst-case error ~±8%). Once a note has been decoded, the exact duration (`samples / 16000`) is stored in the cache and displayed without the tilde.

### Audio acquisition

Three tiers, tried in order:

1. **Own cache** — `~/.local/share/wavo/audio/<msg_id>.ogg`.
2. **Bridge store** — `store/<chat_jid>/<filename>`. On hit, copy into the own cache.
3. **CDN** — fetch the encrypted blob from `url`, verify against `file_enc_sha256`, derive keys with HKDF-SHA256 (info `WhatsApp Audio Keys`, 112 bytes → IV 16 / cipher key 32 / MAC key 32), verify the trailing 10-byte HMAC over `iv || body`, decrypt AES-256-CBC, verify the plaintext against `file_sha256`, then store in the own cache.

Tier 2 copying is the mechanism behind requirement 5: WhatsApp expires old media, after which tier 3 fails permanently. At roughly 50 KB per note, caching all 283 costs about 14 MB.

Unlike the prior-art script, decryption uses RustCrypto crates in-process rather than an `openssl` subprocess.

### Transcription

whisper-rs requires 16 kHz mono f32 PCM; voice notes are 48 kHz Ogg/Opus. One ffmpeg subprocess bridges the gap:

```
ffmpeg -i <ogg> -f f32le -ar 16000 -ac 1 -
```

Its stdout is read directly into a `Vec<f32>` and handed to whisper. Exact duration falls out as `samples / 16000`.

ffmpeg is therefore a runtime dependency. This is a deliberate trade: the crypto is a small amount of vetted library code and belongs in-process, whereas pure-Rust Opus decoding would mean `symphonia` plus libopus bindings to reproduce what ffmpeg already does reliably. ffmpeg is already present at `/opt/homebrew/bin/ffmpeg` and is a whisper prerequisite regardless.

The whisper model is loaded once per session and kept resident, so only the first transcription pays the load cost.

whisper-rs must be declared with `features = ["metal"]`. Its default feature set is empty, so omitting this silently falls back to CPU/BLAS and forfeits the entire performance goal. Measured on an M1 Pro: 2.07s for a 13.5s note with Metal, versus 13.5s on CPU.

### Cache

SQLite in WAL mode at `~/.local/share/wavo/cache.db`:

```sql
CREATE TABLE audio (
  msg_id        TEXT    NOT NULL,
  chat_jid      TEXT    NOT NULL,
  path          TEXT    NOT NULL,
  bytes         INTEGER NOT NULL,
  duration_secs REAL,
  sha256        BLOB,
  cached_at     INTEGER NOT NULL,
  PRIMARY KEY (msg_id, chat_jid)
);

CREATE TABLE transcript (
  msg_id     TEXT    NOT NULL,
  chat_jid   TEXT    NOT NULL,
  model      TEXT    NOT NULL,
  language   TEXT    NOT NULL,
  text       TEXT    NOT NULL,
  elapsed_ms INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (msg_id, chat_jid, model, language)
);
```

`model` and `language` are part of the transcript primary key, so changing either re-transcribes rather than serving a result produced under different settings. The `r` key forces re-transcription, replacing the row for the current model and language.

### TUI

```
┌ wavo ─ 283 voice notes ──────────────────────┬─ Bruno · 30 Jul 14:38 ─────────┐
│ ▸ 30 Jul 14:38  Bruno                0:13  ✓  │                                │
│   30 Jul 12:46  Diego Martins     ~0:18  ✓  │ Oi Pedro, tudo bem? Então      │
│   30 Jul 12:37  Bruno               ~0:15     │ sobre aquilo que a gente       │
│   29 Jul 16:04  Marcos               0:34  ✓  │ conversou ontem...             │
│   13 Jul 13:10  Ana · Trabalho  ~0:22  ⚠  │                                │
├──────────────────────────────────────────────┴────────────────────────────────┤
│ ↑↓ move   ⏎ transcribe   / filter   y copy   r re-transcribe   q quit         │
└───────────────────────────────────────────────────────────────────────────────┘
```

Row markers: `✓` cached transcript, `⚠` media unavailable from all three tiers, animated spinner while transcribing.

Moving the cursor performs cache reads only and never triggers work, so navigation is always instant. `Enter` dispatches transcription to the worker thread; the progress bar is driven by whisper.cpp's progress callback and the list remains interactive throughout. `/` filters by resolved sender name. `y` copies the visible transcript to the clipboard.

### First run

The GGML model (`ggml-large-v3-turbo.bin`, ~1.6 GB) is not present — the existing `~/.cache/whisper/large-v3-turbo.pt` is PyTorch format and unusable by whisper.cpp. On first launch `wavo` reports the size and destination and asks for confirmation before downloading. Later runs `mmap` the file.

### CLI surface

```
wavo                  # TUI, 50 most recent received voice notes
wavo --limit 200      # change how many are listed
wavo --lang auto      # default: pt
wavo --from "Bruno"    # pre-filter by resolved sender name
wavo --model <name>   # default: large-v3-turbo
```

## Failure handling

| Situation | Behaviour |
|---|---|
| Bridge DB missing, or schema check fails | Fail fast at startup, naming the file and the missing table or column |
| `SQLITE_BUSY` while reading | 5s `busy_timeout`, then report that the bridge is writing and to retry; never panic |
| Media unavailable from all three tiers | Row marked `⚠`, remains browsable; `Enter` explains the media expired off WhatsApp's servers |
| `file_enc_sha256`, HMAC, or `file_sha256` mismatch | Refuse to cache, report corruption; do not transcribe unverified bytes |
| ffmpeg absent, or model file absent | Actionable message naming the install or download command |

`messages.db` uses a rollback journal rather than WAL, and the Go bridge writes to it whenever a message arrives, so a writer's exclusive lock can produce `SQLITE_BUSY` in a reader. The database is opened `mode=ro` with a busy timeout. Switching it to WAL is not an option — that would require write access to another process's database.

A single unavailable or corrupt audio never terminates the session.

## Testing

- **Crypto** — a fixture built from a real store file: `media_key` plus encrypted blob, asserting the decrypted output matches the recorded `file_sha256`. This is the regression guard on porting HKDF/AES from the Python prior art.
- **Name resolution** — bare-number sender, `@lid` sender, group row, contact miss requiring a `lid_map` cross-map, and the empty-`full_name`-with-`push_name` case that both verified contacts exhibit.
- **Cache** — tmpdir round-trip; assert that differing `model` or `language` produces a separate row rather than a cache hit.
- **Duration estimate** — bytes to seconds within the measured tolerance.

Not covered: ratatui rendering and whisper transcription accuracy. Both are brittle to assert and low value.

## Conventions

- Zero code comments. Where intent is non-obvious, express it through naming, types, or a test.
- Rust 2021 edition, `rustc` **1.95 or newer** — `rusqlite` 0.40 pulls `libsqlite3-sys` 0.38, whose build script uses `cfg_select!`, stabilized in 1.95. Pinned via `rust-toolchain.toml`.

## Definition of done

- `wavo` lists the 50 most recent received voice notes with correctly resolved sender names, including group senders.
- Selecting an uncached note transcribes and displays it; a 15-second note completes in under 5 seconds after the model is resident.
- Re-selecting a transcribed note displays the text with no recomputation.
- Audio decrypted through any tier is retained locally and survives deletion of the bridge's `store/` directory.
- The listed tests pass.
- A note whose media is unavailable is marked and explained without crashing the session.

## Open questions

None.
