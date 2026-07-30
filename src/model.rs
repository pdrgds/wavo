pub const BYTES_PER_SEC: f64 = 2250.0;

#[derive(Debug, Clone, PartialEq)]
pub struct VoiceNote {
    pub msg_id: String,
    pub chat_jid: String,
    pub sender: String,
    pub timestamp: i64,
    pub filename: String,
    pub file_length: i64,
    pub url: String,
    pub media_key: Vec<u8>,
    pub file_sha256: Vec<u8>,
    pub file_enc_sha256: Vec<u8>,
    pub display_name: String,
    pub group_name: Option<String>,
}

impl VoiceNote {
    pub fn label(&self) -> String {
        match &self.group_name {
            Some(g) => format!("{} · {}", self.display_name, g),
            None => self.display_name.clone(),
        }
    }
}

pub fn estimate_duration_secs(file_length: i64) -> f64 {
    file_length as f64 / BYTES_PER_SEC
}

pub fn format_duration(secs: f64) -> String {
    let total = secs.round() as i64;
    format!("{}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_duration_from_byte_length() {
        assert_eq!(estimate_duration_secs(27081).round(), 12.0);
        assert_eq!(estimate_duration_secs(6303).round(), 3.0);
    }

    #[test]
    fn formats_duration_as_minutes_and_seconds() {
        assert_eq!(format_duration(13.4), "0:13");
        assert_eq!(format_duration(34.2), "0:34");
        assert_eq!(format_duration(75.0), "1:15");
    }
}
