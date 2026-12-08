use anyhow::{anyhow, Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const FILTER_SEARCH_DEPTH: usize = 2000;
const NOTE_COLUMNS: &str = "m.id, m.chat_jid, m.sender, m.timestamp, m.filename, m.file_length,
                    m.url, m.media_key, m.file_sha256, m.file_enc_sha256, c.name";

#[derive(Debug)]
pub struct BridgeStore {
    pub root: PathBuf,
    messages: Connection,
    contacts: Connection,
}

fn open_ro(path: &Path) -> Result<Connection> {
    if !path.exists() {
        return Err(anyhow!("not found: {}", path.display()));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .with_context(|| format!("opening {}", path.display()))?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

impl BridgeStore {
    pub fn open(root: &Path) -> Result<Self> {
        let messages = open_ro(&root.join("messages.db")).context("messages.db")?;
        let contacts = open_ro(&root.join("whatsapp.db")).context("whatsapp.db")?;
        let store = Self {
            root: root.to_path_buf(),
            messages,
            contacts,
        };
        store.check_schema()?;
        Ok(store)
    }

    pub fn list_voice_notes(&self, limit: usize) -> Result<Vec<crate::model::VoiceNote>> {
        self.query_notes(
            &format!(
                "SELECT {NOTE_COLUMNS} FROM messages m LEFT JOIN chats c ON c.jid = m.chat_jid
                 WHERE m.media_type = 'audio' AND m.is_from_me = 0
                 ORDER BY m.timestamp DESC
                 LIMIT ?1"
            ),
            rusqlite::params![limit as i64],
        )
    }

    pub fn find_audio(&self, chat_jid: &str, msg_id: &str) -> Result<Option<crate::model::VoiceNote>> {
        let mut notes = self.query_notes(
            &format!(
                "SELECT {NOTE_COLUMNS} FROM messages m LEFT JOIN chats c ON c.jid = m.chat_jid
                 WHERE m.media_type = 'audio' AND m.chat_jid = ?1 AND m.id = ?2
                 LIMIT 1"
            ),
            rusqlite::params![chat_jid, msg_id],
        )?;
        Ok(notes.pop())
    }

    fn query_notes<P: rusqlite::Params>(&self, sql: &str, params: P) -> Result<Vec<crate::model::VoiceNote>> {
        let mut stmt = self.messages.prepare(sql)?;
        let rows = stmt.query_map(params, |row| {
            let chat_jid: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
            let sender: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
            let ts: String = row.get::<_, Option<String>>(3)?.unwrap_or_default();
            let chat_name: Option<String> = row.get(10)?;
            Ok((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                chat_jid,
                sender,
                ts,
                row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                row.get::<_, Option<i64>>(5)?.unwrap_or_default(),
                row.get::<_, Option<String>>(6)?.unwrap_or_default(),
                row.get::<_, Option<Vec<u8>>>(7)?.unwrap_or_default(),
                row.get::<_, Option<Vec<u8>>>(8)?.unwrap_or_default(),
                row.get::<_, Option<Vec<u8>>>(9)?.unwrap_or_default(),
                chat_name,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (msg_id, chat_jid, sender, ts, filename, file_length, url, media_key, file_sha256, file_enc_sha256, chat_name) = row?;
            let is_group = chat_jid.ends_with("@g.us");
            let resolved = resolve_name(&self.contacts, &sender);
            let display_name = resolved
                .or_else(|| if is_group { None } else { chat_name.clone() })
                .unwrap_or_else(|| sender.clone());

            out.push(crate::model::VoiceNote {
                msg_id,
                chat_jid,
                sender,
                timestamp: parse_timestamp(&ts),
                filename,
                file_length,
                url,
                media_key,
                file_sha256,
                file_enc_sha256,
                display_name,
                group_name: if is_group { chat_name } else { None },
            });
        }
        Ok(out)
    }

    pub fn load_notes(&self, from: Option<&str>, limit: usize) -> Result<Vec<crate::model::VoiceNote>> {
        let pool = if from.is_some() {
            limit.max(FILTER_SEARCH_DEPTH)
        } else {
            limit
        };
        let mut notes = self.list_voice_notes(pool)?;
        if let Some(f) = from {
            let f = f.to_lowercase();
            notes.retain(|n| n.label().to_lowercase().contains(&f));
            notes.truncate(limit);
        }
        Ok(notes)
    }

    fn check_schema(&self) -> Result<()> {
        self.messages
            .prepare("SELECT id, chat_jid, sender, timestamp, media_type, filename, url, media_key, file_sha256, file_enc_sha256, file_length, is_from_me FROM messages LIMIT 0")
            .context("messages table schema changed")?;
        self.contacts
            .prepare("SELECT their_jid, first_name, full_name, push_name, business_name FROM whatsmeow_contacts LIMIT 0")
            .context("whatsmeow_contacts schema changed")?;
        self.contacts
            .prepare("SELECT lid, pn FROM whatsmeow_lid_map LIMIT 0")
            .context("whatsmeow_lid_map schema changed")?;
        Ok(())
    }
}

pub struct NoteSource {
    pub store: BridgeStore,
    pub from: Option<String>,
    pub limit: usize,
}

impl NoteSource {
    pub fn load(&self) -> Result<Vec<crate::model::VoiceNote>> {
        self.store.load_notes(self.from.as_deref(), self.limit)
    }

    pub fn db_path(&self) -> PathBuf {
        self.store.root.join("messages.db")
    }
}

fn parse_timestamp(raw: &str) -> i64 {
    chrono::DateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%:z")
        .map(|d| d.timestamp())
        .unwrap_or(0)
}

fn lookup_contact(conn: &Connection, jid: &str) -> Option<String> {
    conn.query_row(
        "SELECT full_name, push_name, business_name, first_name
         FROM whatsmeow_contacts WHERE their_jid = ?1",
        [jid],
        |row| {
            for i in 0..4 {
                let v: Option<String> = row.get(i)?;
                if let Some(v) = v {
                    if !v.trim().is_empty() {
                        return Ok(Some(v));
                    }
                }
            }
            Ok(None)
        },
    )
    .ok()
    .flatten()
}

pub fn resolve_name(conn: &Connection, sender: &str) -> Option<String> {
    let (local, is_lid) = match sender.split_once('@') {
        Some((l, "lid")) => (l.to_string(), true),
        Some((l, _)) => (l.to_string(), false),
        None => (sender.to_string(), false),
    };

    let primary = if is_lid {
        format!("{local}@lid")
    } else {
        format!("{local}@s.whatsapp.net")
    };
    if let Some(name) = lookup_contact(conn, &primary) {
        return Some(name);
    }

    let alternate: Option<String> = if is_lid {
        conn.query_row(
            "SELECT pn FROM whatsmeow_lid_map WHERE lid = ?1",
            [&local],
            |r| r.get(0),
        )
        .ok()
        .map(|pn: String| format!("{pn}@s.whatsapp.net"))
    } else {
        conn.query_row(
            "SELECT lid FROM whatsmeow_lid_map WHERE pn = ?1",
            [&local],
            |r| r.get(0),
        )
        .ok()
        .map(|lid: String| format!("{lid}@lid"))
    };

    alternate.and_then(|jid| lookup_contact(conn, &jid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_a_missing_database_clearly() {
        let err = BridgeStore::open(std::path::Path::new("/nonexistent/store")).unwrap_err();
        assert!(err.to_string().contains("messages.db"));
    }

    fn write_store_fixture(dir: &std::path::Path) {
        let messages = Connection::open(dir.join("messages.db")).unwrap();
        messages
            .execute_batch(
                "CREATE TABLE messages (id TEXT, chat_jid TEXT, sender TEXT, timestamp TEXT,
                    media_type TEXT, filename TEXT, url TEXT, media_key BLOB,
                    file_sha256 BLOB, file_enc_sha256 BLOB, file_length INTEGER, is_from_me INTEGER);
                 CREATE TABLE chats (jid TEXT PRIMARY KEY, name TEXT);
                 INSERT INTO chats VALUES ('c1@s.whatsapp.net','Some Chat');",
            )
            .unwrap();
        messages
            .execute(
                "INSERT INTO messages VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                rusqlite::params![
                    "m1",
                    "c1@s.whatsapp.net",
                    "5521@s.whatsapp.net",
                    "2026-01-01 10:00:00+00:00",
                    "audio",
                    "a.ogg",
                    "http://x",
                    vec![1u8, 2, 3],
                    vec![4u8, 5, 6],
                    vec![7u8, 8, 9],
                    100i64,
                    0i64
                ],
            )
            .unwrap();
        messages
            .execute(
                "INSERT INTO messages (id, chat_jid, media_type, timestamp, is_from_me) VALUES (?1,?2,?3,?4,?5)",
                rusqlite::params!["m2", "c1@s.whatsapp.net", "audio", "2026-01-01 10:05:00+00:00", 0i64],
            )
            .unwrap();

        let contacts = Connection::open(dir.join("whatsapp.db")).unwrap();
        contacts
            .execute_batch(
                "CREATE TABLE whatsmeow_contacts (our_jid TEXT, their_jid TEXT, first_name TEXT,
                    full_name TEXT, push_name TEXT, business_name TEXT);
                 CREATE TABLE whatsmeow_lid_map (lid TEXT PRIMARY KEY, pn TEXT UNIQUE NOT NULL);",
            )
            .unwrap();
    }

    #[test]
    fn a_note_with_null_columns_does_not_abort_the_whole_listing() {
        let dir = tempfile::tempdir().unwrap();
        write_store_fixture(dir.path());
        let store = BridgeStore::open(dir.path()).unwrap();
        let notes = store.list_voice_notes(10).unwrap();
        assert_eq!(notes.len(), 2);
        assert!(notes.iter().any(|n| n.msg_id == "m2" && n.filename.is_empty()));
    }

    #[test]
    fn find_audio_returns_the_note_by_chat_and_id() {
        let dir = tempfile::tempdir().unwrap();
        write_store_fixture(dir.path());
        let store = BridgeStore::open(dir.path()).unwrap();
        let note = store.find_audio("c1@s.whatsapp.net", "m2").unwrap().unwrap();
        assert_eq!(note.msg_id, "m2");
        assert!(store.find_audio("c1@s.whatsapp.net", "missing").unwrap().is_none());
        assert!(store.find_audio("other@s.whatsapp.net", "m2").unwrap().is_none());
    }

    #[test]
    fn load_notes_returns_the_most_recent_first_within_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        write_store_fixture(dir.path());
        let store = BridgeStore::open(dir.path()).unwrap();

        assert_eq!(store.load_notes(None, 10).unwrap().len(), 2);
        let one = store.load_notes(None, 1).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].msg_id, "m2");
    }

    #[test]
    fn load_notes_with_a_from_filter_keeps_matching_senders_and_truncates() {
        let dir = tempfile::tempdir().unwrap();
        write_store_fixture(dir.path());
        let store = BridgeStore::open(dir.path()).unwrap();

        assert_eq!(store.load_notes(Some("Some Chat"), 10).unwrap().len(), 2);
        assert_eq!(store.load_notes(Some("Some Chat"), 1).unwrap().len(), 1);
        assert!(store.load_notes(Some("nobody"), 10).unwrap().is_empty());
    }

    #[test]
    fn load_notes_sees_rows_committed_after_the_store_was_opened() {
        let dir = tempfile::tempdir().unwrap();
        write_store_fixture(dir.path());
        let store = BridgeStore::open(dir.path()).unwrap();
        assert_eq!(store.load_notes(None, 100).unwrap().len(), 2);

        let writer = Connection::open(dir.path().join("messages.db")).unwrap();
        writer
            .execute(
                "INSERT INTO messages (id, chat_jid, media_type, timestamp, is_from_me) VALUES (?1,?2,?3,?4,?5)",
                rusqlite::params!["m3", "c1@s.whatsapp.net", "audio", "2026-01-01 10:10:00+00:00", 0i64],
            )
            .unwrap();
        drop(writer);

        let after = store.load_notes(None, 100).unwrap();
        assert_eq!(after.len(), 3);
        assert_eq!(after[0].msg_id, "m3");
    }

    fn fixture() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE whatsmeow_contacts (our_jid TEXT, their_jid TEXT, first_name TEXT,
                full_name TEXT, push_name TEXT, business_name TEXT);
             CREATE TABLE whatsmeow_lid_map (lid TEXT PRIMARY KEY, pn TEXT UNIQUE NOT NULL);
             INSERT INTO whatsmeow_contacts VALUES ('me','5521970000001@s.whatsapp.net','','','Bruno','');
             INSERT INTO whatsmeow_contacts VALUES ('me','5521970000002@lid','','','Ana Ferreira','');
             INSERT INTO whatsmeow_contacts VALUES ('me','5521970000003@s.whatsapp.net','Carlos','Carlos RS','pushy','');
             INSERT INTO whatsmeow_lid_map VALUES ('5521970000005','5521970000001');
             INSERT INTO whatsmeow_lid_map VALUES ('5521970000002','5521970000004');",
        )
        .unwrap();
        c
    }

    #[test]
    fn resolves_a_bare_number_sender() {
        assert_eq!(resolve_name(&fixture(), "5521970000001"), Some("Bruno".into()));
    }

    #[test]
    fn resolves_a_lid_sender_from_a_group() {
        assert_eq!(
            resolve_name(&fixture(), "5521970000002@lid"),
            Some("Ana Ferreira".into())
        );
    }

    #[test]
    fn prefers_full_name_over_push_name() {
        assert_eq!(
            resolve_name(&fixture(), "5521970000003"),
            Some("Carlos RS".into())
        );
    }

    #[test]
    fn returns_none_for_an_unknown_sender() {
        assert_eq!(resolve_name(&fixture(), "5500000000000"), None);
    }

    #[test]
    fn cross_maps_a_lid_to_its_phone_contact() {
        assert_eq!(
            resolve_name(&fixture(), "5521970000005@lid"),
            Some("Bruno".into())
        );
    }

    #[test]
    fn lists_the_real_store_when_present() {
        let root = std::path::Path::new(
            "/Users/example/whatsapp-mcp/whatsapp-bridge/store",
        );
        if !root.join("messages.db").exists() {
            return;
        }
        let store = BridgeStore::open(root).unwrap();
        let notes = store.list_voice_notes(10).unwrap();
        assert!(!notes.is_empty());
        for n in &notes {
            assert!(!n.msg_id.is_empty());
            assert!(!n.display_name.is_empty());
            assert!(!n.media_key.is_empty());
        }
    }
}
