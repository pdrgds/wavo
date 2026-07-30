use anyhow::{anyhow, Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::time::Duration;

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
}
