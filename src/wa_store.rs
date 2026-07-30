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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_a_missing_database_clearly() {
        let err = BridgeStore::open(std::path::Path::new("/nonexistent/store")).unwrap_err();
        assert!(err.to_string().contains("messages.db"));
    }
}
