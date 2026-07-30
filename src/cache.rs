use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct CachedAudio {
    pub path: String,
    pub bytes: i64,
    pub duration_secs: Option<f64>,
    pub sha256: Option<Vec<u8>>,
}

pub struct Cache {
    conn: Connection,
    pub audio_dir: PathBuf,
}

impl Cache {
    pub fn open_at(dir: &Path) -> Result<Self> {
        let audio_dir = dir.join("audio");
        std::fs::create_dir_all(&audio_dir).context("creating cache audio dir")?;
        let conn = Connection::open(dir.join("cache.db"))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS audio (
                msg_id TEXT NOT NULL, chat_jid TEXT NOT NULL, path TEXT NOT NULL,
                bytes INTEGER NOT NULL, duration_secs REAL, sha256 BLOB,
                cached_at INTEGER NOT NULL, PRIMARY KEY (msg_id, chat_jid));
             CREATE TABLE IF NOT EXISTS transcript (
                msg_id TEXT NOT NULL, chat_jid TEXT NOT NULL, model TEXT NOT NULL,
                language TEXT NOT NULL, text TEXT NOT NULL, elapsed_ms INTEGER NOT NULL,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (msg_id, chat_jid, model, language));",
        )?;
        Ok(Self { conn, audio_dir })
    }

    pub fn open_default() -> Result<Self> {
        let dirs = directories::ProjectDirs::from("", "", "wavo")
            .context("resolving cache directory")?;
        Self::open_at(dirs.data_dir())
    }

    pub fn get_transcript(&self, msg_id: &str, chat_jid: &str, model: &str, lang: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT text FROM transcript WHERE msg_id=?1 AND chat_jid=?2 AND model=?3 AND language=?4",
                (msg_id, chat_jid, model, lang),
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn put_transcript(&self, msg_id: &str, chat_jid: &str, model: &str, lang: &str, text: &str, elapsed_ms: i64) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO transcript
             (msg_id, chat_jid, model, language, text, elapsed_ms, created_at)
             VALUES (?1,?2,?3,?4,?5,?6, strftime('%s','now'))",
            (msg_id, chat_jid, model, lang, text, elapsed_ms),
        )?;
        Ok(())
    }

    pub fn get_audio(&self, msg_id: &str, chat_jid: &str) -> Result<Option<CachedAudio>> {
        Ok(self
            .conn
            .query_row(
                "SELECT path, bytes, duration_secs, sha256 FROM audio WHERE msg_id=?1 AND chat_jid=?2",
                (msg_id, chat_jid),
                |r| {
                    Ok(CachedAudio {
                        path: r.get(0)?,
                        bytes: r.get(1)?,
                        duration_secs: r.get(2)?,
                        sha256: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn put_audio(&self, msg_id: &str, chat_jid: &str, path: &str, bytes: i64, duration: Option<f64>, sha256: &[u8]) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO audio
             (msg_id, chat_jid, path, bytes, duration_secs, sha256, cached_at)
             VALUES (?1,?2,?3,?4,?5,?6, strftime('%s','now'))",
            (msg_id, chat_jid, path, bytes, duration, sha256),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache() -> (tempfile::TempDir, Cache) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open_at(dir.path()).unwrap();
        (dir, cache)
    }

    #[test]
    fn round_trips_a_transcript() {
        let (_d, c) = temp_cache();
        assert_eq!(c.get_transcript("m1", "j1", "turbo", "pt").unwrap(), None);
        c.put_transcript("m1", "j1", "turbo", "pt", "olá mundo", 1200).unwrap();
        assert_eq!(
            c.get_transcript("m1", "j1", "turbo", "pt").unwrap(),
            Some("olá mundo".to_string())
        );
    }

    #[test]
    fn keys_transcripts_by_model_and_language() {
        let (_d, c) = temp_cache();
        c.put_transcript("m1", "j1", "turbo", "pt", "português", 1).unwrap();
        assert_eq!(c.get_transcript("m1", "j1", "turbo", "en").unwrap(), None);
        assert_eq!(c.get_transcript("m1", "j1", "small", "pt").unwrap(), None);
    }

    #[test]
    fn overwrites_on_retranscribe() {
        let (_d, c) = temp_cache();
        c.put_transcript("m1", "j1", "turbo", "pt", "first", 1).unwrap();
        c.put_transcript("m1", "j1", "turbo", "pt", "second", 1).unwrap();
        assert_eq!(
            c.get_transcript("m1", "j1", "turbo", "pt").unwrap(),
            Some("second".to_string())
        );
    }

    #[test]
    fn round_trips_audio_metadata() {
        let (_d, c) = temp_cache();
        assert_eq!(c.get_audio("m1", "j1").unwrap().is_none(), true);
        c.put_audio("m1", "j1", "/tmp/a.ogg", 27081, Some(13.48), &[]).unwrap();
        let got = c.get_audio("m1", "j1").unwrap().unwrap();
        assert_eq!(got.path, "/tmp/a.ogg");
        assert_eq!(got.duration_secs, Some(13.48));
    }

    #[test]
    fn round_trips_a_sha256_alongside_audio_metadata() {
        let (_d, c) = temp_cache();
        let sha = [7u8; 32];
        c.put_audio("m1", "j1", "/tmp/a.ogg", 27081, Some(13.48), &sha).unwrap();
        let got = c.get_audio("m1", "j1").unwrap().unwrap();
        assert_eq!(got.sha256.as_deref(), Some(&sha[..]));
    }

    #[test]
    fn waits_on_a_busy_database_instead_of_failing_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open_at(dir.path()).unwrap();

        let blocker = Connection::open(dir.path().join("cache.db")).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let start = std::time::Instant::now();
        let handle = std::thread::spawn(move || {
            let ok = cache.put_audio("m1", "j1", "/tmp/a.ogg", 1, None, &[]).is_ok();
            (ok, start.elapsed())
        });

        std::thread::sleep(std::time::Duration::from_millis(150));
        blocker.execute_batch("COMMIT").unwrap();

        let (ok, elapsed) = handle.join().unwrap();
        assert!(ok);
        assert!(elapsed >= std::time::Duration::from_millis(100));
    }

    #[test]
    fn configures_an_explicit_five_second_busy_timeout() {
        let (_d, c) = temp_cache();
        let ms: i64 = c
            .conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ms, 5000);
    }
}
