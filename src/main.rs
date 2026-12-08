mod cache;
mod crypto;
mod headless;
mod media;
mod model;
mod transcribe;
mod tui;
mod wa_store;

use anyhow::{Context, Result};
use clap::Parser;
use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::mpsc;

#[derive(Parser)]
#[command(name = "wavo", about = "Browse and transcribe WhatsApp voice notes")]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,

    #[arg(long, default_value_t = 50)]
    limit: usize,

    #[arg(long, default_value = "pt", global = true)]
    lang: String,

    #[arg(long, default_value = "large-v3-turbo", global = true)]
    model: String,

    #[arg(long)]
    from: Option<String>,

    #[arg(long, global = true)]
    store: Option<PathBuf>,
}

#[derive(clap::Subcommand)]
enum Command {
    #[command(about = "Transcribe one voice note and print the text")]
    Transcribe { chat_jid: String, msg_id: String },
}

fn default_store_path() -> PathBuf {
    directories::BaseDirs::new()
        .map(|d| d.home_dir().join("whatsapp-mcp/whatsapp-bridge/store"))
        .unwrap_or_else(|| PathBuf::from("whatsapp-mcp/whatsapp-bridge/store"))
}

fn ensure_model(dir: &std::path::Path, model: &str) -> Result<PathBuf> {
    let path = transcribe::model_path_in(dir, model);
    if path.exists() {
        return Ok(path);
    }
    println!("Model {model} is not present.");
    println!("  download: {}", transcribe::model_url(model));
    println!("  destination: {}", path.display());
    println!("  size: roughly 1.6 GB");
    print!("Download now? [y/N] ");
    std::io::stdout().flush()?;

    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !answer.trim().eq_ignore_ascii_case("y") {
        anyhow::bail!("model required; aborting");
    }
    println!("Downloading…");
    transcribe::download_model(model, &path)?;
    println!("Done.");
    Ok(path)
}

fn main() -> Result<()> {
    whisper_rs::install_logging_hooks();

    let args = Args::parse();

    let store_path = args.store.clone().unwrap_or_else(default_store_path);
    if let Some(Command::Transcribe { chat_jid, msg_id }) = &args.command {
        let dirs = directories::ProjectDirs::from("", "", "wavo")
            .context("resolving the cache directory")?;
        let cache_dir = dirs.data_dir().to_path_buf();
        std::fs::create_dir_all(&cache_dir)?;
        let cache = cache::Cache::open_at(&cache_dir)?;
        let model_file = transcribe::model_path_in(&cache_dir, &args.model);
        let text = headless::transcribe_one(
            &store_path, &cache, &model_file, &args.model, &args.lang, chat_jid, msg_id,
        )?;
        println!("{}", text.trim());
        return Ok(());
    }
    let store = wa_store::BridgeStore::open(&store_path)
        .context("opening the whatsapp-bridge store")?;
    let notes = store.load_notes(args.from.as_deref(), args.limit)?;
    if notes.is_empty() {
        println!("No received voice notes found.");
        return Ok(());
    }

    let dirs = directories::ProjectDirs::from("", "", "wavo")
        .context("resolving the cache directory")?;
    let cache_dir = dirs.data_dir().to_path_buf();
    std::fs::create_dir_all(&cache_dir)?;

    if !std::io::stdin().is_terminal() {
        anyhow::bail!("wavo needs an interactive terminal");
    }
    let model_file = ensure_model(&cache_dir, &args.model)?;

    let cache = cache::Cache::open_at(&cache_dir)?;
    let mut cached = HashSet::new();
    let mut durations = HashMap::new();
    for n in &notes {
        if cache
            .get_transcript(&n.msg_id, &n.chat_jid, &args.model, &args.lang)?
            .is_some()
        {
            cached.insert(n.msg_id.clone());
        }
        if let Some(a) = cache.get_audio(&n.msg_id, &n.chat_jid)? {
            if let Some(d) = a.duration_secs {
                durations.insert(n.msg_id.clone(), d);
            }
        }
    }

    let (job_tx, job_rx) = mpsc::channel();
    let (res_tx, res_rx) = mpsc::channel();
    tui::spawn_worker(
        job_rx,
        res_tx,
        store_path.clone(),
        cache_dir.clone(),
        model_file,
        args.model.clone(),
        args.lang.clone(),
    );

    let source = wa_store::NoteSource {
        store,
        from: args.from,
        limit: args.limit,
    };
    let mut app = tui::App::new(notes);
    app.refresh_preview(&cache, &args.model, &args.lang);
    tui::run(app, job_tx, res_rx, cached, durations, cache, args.model, args.lang, source)
}

#[cfg(test)]
mod e2e {
    use std::path::Path;
    use std::time::Instant;

    const STORE: &str = "/Users/example/whatsapp-mcp/whatsapp-bridge/store";
    const MODEL: &str = "large-v3-turbo";

    #[test]
    #[ignore]
    fn transcribes_a_real_note_then_serves_it_from_cache() {
        let store_path = Path::new(STORE);
        let dirs = directories::ProjectDirs::from("", "", "wavo").unwrap();
        let model = crate::transcribe::model_path_in(dirs.data_dir(), MODEL);
        if !store_path.join("messages.db").exists() || !model.exists() {
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let cache = crate::cache::Cache::open_at(tmp.path()).unwrap();

        let store = crate::wa_store::BridgeStore::open(store_path).unwrap();
        let notes = store.list_voice_notes(5).unwrap();
        assert!(!notes.is_empty());
        let note = &notes[0];

        let audio = crate::media::acquire(note, store_path, &cache).unwrap();
        assert!(audio.exists());
        assert!(audio.starts_with(&cache.audio_dir));

        let pcm = crate::transcribe::decode_to_pcm(&audio).unwrap();
        let secs = pcm.len() as f64 / crate::transcribe::SAMPLE_RATE as f64;

        let transcriber = crate::transcribe::Transcriber::load(&model, MODEL).unwrap();
        let started = Instant::now();
        let text = transcriber.transcribe(&pcm, "pt").unwrap();
        let elapsed = started.elapsed();
        assert!(!text.trim().is_empty());

        cache
            .put_transcript(&note.msg_id, &note.chat_jid, MODEL, "pt", &text, elapsed.as_millis() as i64)
            .unwrap();

        let lookup = Instant::now();
        let hit = cache.get_transcript(&note.msg_id, &note.chat_jid, MODEL, "pt").unwrap();
        let lookup_took = lookup.elapsed();
        assert_eq!(hit.as_deref(), Some(text.as_str()));

        assert_eq!(cache.get_transcript(&note.msg_id, &note.chat_jid, MODEL, "en").unwrap(), None);

        println!("sender      : {}", note.label());
        println!("audio       : {secs:.2}s");
        println!("transcribed : {elapsed:?}");
        println!("cache hit   : {lookup_took:?}");
        println!("text        : {text}");
    }
}
