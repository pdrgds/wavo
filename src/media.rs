use crate::cache::Cache;
use crate::crypto;
use crate::model::VoiceNote;
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};

pub fn acquire(note: &VoiceNote, store_root: &Path, cache: &Cache) -> Result<PathBuf> {
    if let Some(a) = cache.get_audio(&note.msg_id, &note.chat_jid)? {
        let p = PathBuf::from(&a.path);
        if p.exists() {
            return Ok(p);
        }
    }

    let dest = cache.audio_dir.join(format!("{}.ogg", note.msg_id));

    let from_store = store_root.join(&note.chat_jid).join(&note.filename);
    if from_store.exists() {
        std::fs::copy(&from_store, &dest).context("copying from bridge store")?;
        let bytes = std::fs::metadata(&dest)?.len() as i64;
        cache.put_audio(&note.msg_id, &note.chat_jid, &dest.to_string_lossy(), bytes, None)?;
        return Ok(dest);
    }

    if note.url.is_empty() || note.media_key.is_empty() {
        return Err(anyhow!(
            "audio unavailable: not in cache or bridge store, and no download url"
        ));
    }

    let blob = download(&note.url).map_err(|e| {
        anyhow!("audio unavailable: download failed ({e}); WhatsApp expires old media")
    })?;
    crypto::verify_enc_sha256(&blob, &note.file_enc_sha256)?;
    let plain = crypto::decrypt_media(&blob, &note.media_key, &note.file_sha256)?;
    std::fs::write(&dest, &plain).context("writing decrypted audio")?;
    cache.put_audio(&note.msg_id, &note.chat_jid, &dest.to_string_lossy(), plain.len() as i64, None)?;
    Ok(dest)
}

fn download(url: &str) -> Result<Vec<u8>> {
    let body = ureq::get(url)
        .header("User-Agent", "WhatsApp/2.23.20.0")
        .call()?
        .body_mut()
        .read_to_vec()?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::VoiceNote;

    fn note(filename: &str) -> VoiceNote {
        VoiceNote {
            msg_id: "m1".into(),
            chat_jid: "chat1".into(),
            sender: "5521".into(),
            timestamp: 0,
            filename: filename.into(),
            file_length: 3,
            url: String::new(),
            media_key: vec![],
            file_sha256: vec![],
            file_enc_sha256: vec![],
            display_name: "Someone".into(),
            group_name: None,
        }
    }

    #[test]
    fn finds_audio_in_the_bridge_store() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("store");
        std::fs::create_dir_all(store_root.join("chat1")).unwrap();
        std::fs::write(store_root.join("chat1/a.ogg"), b"abc").unwrap();

        let cache = crate::cache::Cache::open_at(&dir.path().join("cache")).unwrap();
        let path = acquire(&note("a.ogg"), &store_root, &cache).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        assert!(path.starts_with(&cache.audio_dir));
    }

    #[test]
    fn reports_when_audio_is_unavailable_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        let cache = crate::cache::Cache::open_at(&dir.path().join("cache")).unwrap();
        let err = acquire(&note("missing.ogg"), &dir.path().join("store"), &cache).unwrap_err();
        assert!(err.to_string().contains("unavailable"));
    }
}
