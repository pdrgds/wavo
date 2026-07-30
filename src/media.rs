use crate::cache::Cache;
use crate::crypto;
use crate::model::VoiceNote;
use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub fn acquire(note: &VoiceNote, store_root: &Path, cache: &Cache) -> Result<PathBuf> {
    if let Some(a) = cache.get_audio(&note.msg_id, &note.chat_jid)? {
        let p = PathBuf::from(&a.path);
        if let Ok(bytes) = std::fs::read(&p) {
            let intact = match &a.sha256 {
                Some(expected) if !expected.is_empty() => {
                    Sha256::digest(&bytes).as_slice() == expected.as_slice()
                }
                _ => bytes.len() as i64 == a.bytes,
            };
            if intact {
                return Ok(p);
            }
        }
    }

    let dest = cache.audio_dir.join(format!("{}.ogg", note.msg_id));

    let from_store = store_root.join(&note.chat_jid).join(&note.filename);
    if from_store.exists() {
        let bytes = std::fs::read(&from_store).context("reading from bridge store")?;
        let matches = note.file_sha256.is_empty()
            || Sha256::digest(&bytes).as_slice() == note.file_sha256.as_slice();
        if matches {
            write_atomic(&dest, &bytes)?;
            let sha = Sha256::digest(&bytes);
            cache.put_audio(&note.msg_id, &note.chat_jid, &dest.to_string_lossy(), bytes.len() as i64, None, sha.as_slice())?;
            return Ok(dest);
        }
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
    write_atomic(&dest, &plain)?;
    let sha = Sha256::digest(&plain);
    cache.put_audio(&note.msg_id, &note.chat_jid, &dest.to_string_lossy(), plain.len() as i64, None, sha.as_slice())?;
    Ok(dest)
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = dest.with_extension("part");
    std::fs::write(&tmp, bytes).context("writing audio to temp file")?;
    std::fs::rename(&tmp, dest).context("renaming temp audio file into place")?;
    Ok(())
}

fn download(url: &str) -> Result<Vec<u8>> {
    let body = ureq::get(url)
        .config()
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .build()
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

    #[test]
    fn rejects_a_bridge_store_file_that_does_not_match_the_recorded_hash() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("store");
        std::fs::create_dir_all(store_root.join("chat1")).unwrap();
        std::fs::write(store_root.join("chat1/a.ogg"), b"wrong bytes entirely").unwrap();

        let mut n = note("a.ogg");
        n.file_sha256 = Sha256::digest(b"expected bytes").to_vec();

        let cache = crate::cache::Cache::open_at(&dir.path().join("cache")).unwrap();
        let err = acquire(&n, &store_root, &cache).unwrap_err();
        assert!(err.to_string().contains("unavailable"));
    }

    #[test]
    fn accepts_a_bridge_store_file_that_matches_the_recorded_hash() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("store");
        std::fs::create_dir_all(store_root.join("chat1")).unwrap();
        let content = b"correct audio bytes";
        std::fs::write(store_root.join("chat1/a.ogg"), content).unwrap();

        let mut n = note("a.ogg");
        n.file_sha256 = Sha256::digest(content).to_vec();

        let cache = crate::cache::Cache::open_at(&dir.path().join("cache")).unwrap();
        let path = acquire(&n, &store_root, &cache).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), content);
    }

    #[test]
    fn heals_a_corrupted_cached_file_by_refetching_from_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path().join("store");
        std::fs::create_dir_all(store_root.join("chat1")).unwrap();
        let good = b"the real audio bytes";
        std::fs::write(store_root.join("chat1/a.ogg"), good).unwrap();

        let cache = crate::cache::Cache::open_at(&dir.path().join("cache")).unwrap();
        let n = note("a.ogg");

        let dest = cache.audio_dir.join(format!("{}.ogg", n.msg_id));
        std::fs::write(&dest, b"corrupted stale bytes").unwrap();
        let sha = Sha256::digest(good);
        cache
            .put_audio(&n.msg_id, &n.chat_jid, &dest.to_string_lossy(), good.len() as i64, None, sha.as_slice())
            .unwrap();

        let path = acquire(&n, &store_root, &cache).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), good);
    }
}
