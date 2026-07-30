use crate::model::VoiceNote;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::Text;
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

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

    pub fn rows(&self, cached: &std::collections::HashSet<String>) -> Vec<String> {
        self.visible()
            .iter()
            .map(|n| {
                let when = chrono::DateTime::from_timestamp(n.timestamp, 0)
                    .map(|d| d.format("%d %b %H:%M").to_string())
                    .unwrap_or_else(|| "-".into());
                let dur = format!(
                    "~{}",
                    crate::model::format_duration(crate::model::estimate_duration_secs(n.file_length))
                );
                let mark = if cached.contains(&n.msg_id) { "✓" } else { " " };
                format!("{:<16} {:<28} {:>6} {}", when, n.label(), dur, mark)
            })
            .collect()
    }
}

pub fn draw(f: &mut Frame, app: &App, cached: &std::collections::HashSet<String>) {
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(f.area());

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(outer[0]);

    let items: Vec<ListItem> = app.rows(cached).into_iter().map(ListItem::new).collect();
    let mut state = ListState::default();
    state.select(Some(app.selected));
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(format!(
            " wavo — {} voice notes ",
            app.notes.len()
        )))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, panes[0], &mut state);

    let title = app
        .current()
        .map(|n| format!(" {} ", n.label()))
        .unwrap_or_else(|| " — ".into());
    let body = match &app.status {
        Status::Working => "transcribing…".to_string(),
        Status::Failed(e) => e.clone(),
        Status::Idle => app
            .preview
            .clone()
            .unwrap_or_else(|| "Press ⏎ to transcribe".into()),
    };
    f.render_widget(
        Paragraph::new(Text::from(body))
            .wrap(Wrap { trim: true })
            .block(Block::default().borders(Borders::ALL).title(title)),
        panes[1],
    );

    let help = if app.filtering {
        format!("filter: {}", app.filter)
    } else {
        "↑↓ move   ⏎ transcribe   / filter   y copy   r re-transcribe   q quit".into()
    };
    f.render_widget(Paragraph::new(help), outer[1]);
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

    #[test]
    fn renders_rows_with_name_and_duration() {
        let app = app_with(2);
        let rows = app.rows(&std::collections::HashSet::new());
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains("Person 0"));
        assert!(rows[0].contains("~0:01"));
    }

    #[test]
    fn marks_rows_that_have_a_cached_transcript() {
        let app = app_with(2);
        let mut cached = std::collections::HashSet::new();
        cached.insert("m0".to_string());
        let rows = app.rows(&cached);
        assert!(rows[0].contains('✓'));
        assert!(!rows[1].contains('✓'));
    }
}
