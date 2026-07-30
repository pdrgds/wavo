use crate::model::VoiceNote;

pub enum Status {
    Idle,
    Working,
    Failed(String),
}

pub struct App {
    pub notes: Vec<VoiceNote>,
    pub selected: usize,
    pub filter: String,
    pub filtering: bool,
    pub preview: Option<String>,
    pub status: Status,
    pub should_quit: bool,
}

impl App {
    pub fn new(notes: Vec<VoiceNote>) -> Self {
        Self {
            notes,
            selected: 0,
            filter: String::new(),
            filtering: false,
            preview: None,
            status: Status::Idle,
            should_quit: false,
        }
    }

    pub fn visible(&self) -> Vec<&VoiceNote> {
        let f = self.filter.to_lowercase();
        self.notes
            .iter()
            .filter(|n| f.is_empty() || n.label().to_lowercase().contains(&f))
            .collect()
    }

    pub fn select_next(&mut self) {
        let len = self.visible().len();
        if len > 0 && self.selected + 1 < len {
            self.selected += 1;
        }
    }

    pub fn select_prev(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn current(&self) -> Option<VoiceNote> {
        self.visible().get(self.selected).map(|n| (*n).clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with(n: usize) -> App {
        let notes = (0..n)
            .map(|i| crate::model::VoiceNote {
                msg_id: format!("m{i}"),
                chat_jid: "c".into(),
                sender: "s".into(),
                timestamp: 0,
                filename: "f.ogg".into(),
                file_length: 2250,
                url: String::new(),
                media_key: vec![],
                file_sha256: vec![],
                file_enc_sha256: vec![],
                display_name: format!("Person {i}"),
                group_name: None,
            })
            .collect();
        App::new(notes)
    }

    #[test]
    fn moves_the_selection_within_bounds() {
        let mut app = app_with(3);
        assert_eq!(app.selected, 0);
        app.select_next();
        assert_eq!(app.selected, 1);
        app.select_prev();
        app.select_prev();
        assert_eq!(app.selected, 0);
    }

    #[test]
    fn stops_at_the_last_row() {
        let mut app = app_with(2);
        app.select_next();
        app.select_next();
        app.select_next();
        assert_eq!(app.selected, 1);
    }

    #[test]
    fn filters_by_resolved_name() {
        let mut app = app_with(3);
        app.filter = "Person 2".into();
        assert_eq!(app.visible().len(), 1);
        app.filter = "Person".into();
        assert_eq!(app.visible().len(), 3);
    }

    #[test]
    fn handles_an_empty_list() {
        let mut app = app_with(0);
        app.select_next();
        assert_eq!(app.selected, 0);
        assert!(app.visible().is_empty());
    }
}
