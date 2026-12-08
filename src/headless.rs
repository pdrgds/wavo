use crate::cache::Cache;
use crate::media;
use crate::transcribe;
use crate::wa_store::BridgeStore;
use anyhow::{anyhow, Result};
use std::path::Path;
use std::time::Instant;

pub fn transcribe_one(
    store_path: &Path,
    cache: &Cache,
    model_file: &Path,
    model: &str,
    lang: &str,
    chat_jid: &str,
    msg_id: &str,
) -> Result<String> {
    if let Some(text) = cache.get_transcript(msg_id, chat_jid, model, lang)? {
        return Ok(text);
    }
    let store = BridgeStore::open(store_path)?;
    let note = store
        .find_audio(chat_jid, msg_id)?
        .ok_or_else(|| anyhow!("no voice note {msg_id} in {chat_jid}"))?;
    let audio = media::acquire(&note, store_path, cache)?;
    let pcm = transcribe::decode_to_pcm(&audio)?;
    let started = Instant::now();
    let text = transcribe::Transcriber::load(model_file, model)?.transcribe(&pcm, lang)?;
    cache.put_transcript(msg_id, chat_jid, model, lang, &text, started.elapsed().as_millis() as i64)?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_a_cached_transcript_without_opening_the_store() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = Cache::open_at(tmp.path()).unwrap();
        cache
            .put_transcript("m1", "c1@s.whatsapp.net", "large-v3-turbo", "pt", "olá", 10)
            .unwrap();
        let text = transcribe_one(
            Path::new("/nonexistent/store"),
            &cache,
            Path::new("/nonexistent/model.bin"),
            "large-v3-turbo",
            "pt",
            "c1@s.whatsapp.net",
            "m1",
        )
        .unwrap();
        assert_eq!(text, "olá");
    }
}
