use crate::cache::Cache;
use crate::model::VoiceNote;
use crate::transcribe::Transcriber;
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::Text;
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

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

    pub fn refresh_preview(&mut self, cache: &crate::cache::Cache, model: &str, language: &str) {
        self.status = Status::Idle;
        self.preview = self
            .current()
            .and_then(|n| cache.get_transcript(&n.msg_id, &n.chat_jid, model, language).ok())
            .flatten();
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

pub enum Job {
    Transcribe { note: VoiceNote, force: bool },
}

pub enum WorkerMsg {
    Done { msg_id: String, text: String },
    Failed { msg_id: String, error: String },
}

impl App {
    pub fn apply(&mut self, msg: WorkerMsg) {
        match msg {
            WorkerMsg::Done { text, .. } => {
                self.preview = Some(text);
                self.status = Status::Idle;
            }
            WorkerMsg::Failed { error, .. } => {
                self.status = Status::Failed(error);
            }
        }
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

pub fn spawn_worker(
    jobs: Receiver<Job>,
    out: Sender<WorkerMsg>,
    store_root: PathBuf,
    cache_dir: PathBuf,
    model_file: PathBuf,
    model: String,
    language: String,
) {
    std::thread::spawn(move || {
        let cache = match Cache::open_at(&cache_dir) {
            Ok(c) => c,
            Err(e) => {
                let _ = out.send(WorkerMsg::Failed { msg_id: String::new(), error: e.to_string() });
                return;
            }
        };
        let transcriber = match Transcriber::load(&model_file, &model) {
            Ok(t) => t,
            Err(e) => {
                let _ = out.send(WorkerMsg::Failed { msg_id: String::new(), error: e.to_string() });
                return;
            }
        };

        for job in jobs {
            let Job::Transcribe { note, force } = job;
            let msg_id = note.msg_id.clone();
            let result = (|| -> Result<String> {
                if !force {
                    if let Some(t) = cache.get_transcript(&note.msg_id, &note.chat_jid, &model, &language)? {
                        return Ok(t);
                    }
                }
                let path = crate::media::acquire(&note, &store_root, &cache)?;
                let pcm = crate::transcribe::decode_to_pcm(&path)?;
                let secs = pcm.len() as f64 / crate::transcribe::SAMPLE_RATE as f64;
                let started = Instant::now();
                let text = transcriber.transcribe(&pcm, &language)?;
                let audio_bytes = std::fs::read(&path)?;
                let sha = Sha256::digest(&audio_bytes);
                cache.put_audio(&note.msg_id, &note.chat_jid, &path.to_string_lossy(),
                    audio_bytes.len() as i64, Some(secs), sha.as_slice())?;
                cache.put_transcript(&note.msg_id, &note.chat_jid, &model, &language,
                    &text, started.elapsed().as_millis() as i64)?;
                Ok(text)
            })();

            let _ = match result {
                Ok(text) => out.send(WorkerMsg::Done { msg_id, text }),
                Err(e) => out.send(WorkerMsg::Failed { msg_id, error: e.to_string() }),
            };
        }
    });
}

pub fn run(
    mut app: App,
    jobs: Sender<Job>,
    results: Receiver<WorkerMsg>,
    mut cached: HashSet<String>,
    cache: Cache,
    model: String,
    language: String,
) -> Result<()> {
    let mut terminal = ratatui::init();
    let outcome = (|| -> Result<()> {
        loop {
            terminal.draw(|f| draw(f, &app, &cached))?;

            while let Ok(msg) = results.try_recv() {
                if let WorkerMsg::Done { msg_id, .. } = &msg {
                    cached.insert(msg_id.clone());
                }
                app.apply(msg);
            }

            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            let Event::Key(key) = event::read()? else { continue };
            if key.kind != KeyEventKind::Press {
                continue;
            }

            if app.filtering {
                match key.code {
                    KeyCode::Esc | KeyCode::Enter => app.filtering = false,
                    KeyCode::Backspace => { app.filter.pop(); app.selected = 0; }
                    KeyCode::Char(c) => { app.filter.push(c); app.selected = 0; }
                    _ => {}
                }
                app.refresh_preview(&cache, &model, &language);
                continue;
            }

            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Down | KeyCode::Char('j') => {
                    app.select_next();
                    app.refresh_preview(&cache, &model, &language);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    app.select_prev();
                    app.refresh_preview(&cache, &model, &language);
                }
                KeyCode::Char('/') => { app.filtering = true; app.filter.clear(); }
                KeyCode::Char('y') => {
                    if let Some(text) = app.preview.clone() {
                        if let Ok(mut cb) = arboard::Clipboard::new() {
                            let _ = cb.set_text(text);
                        }
                    }
                }
                KeyCode::Enter | KeyCode::Char('r') => {
                    if let Some(note) = app.current() {
                        let force = key.code == KeyCode::Char('r');
                        app.status = Status::Working;
                        app.preview = None;
                        let _ = jobs.send(Job::Transcribe { note, force });
                    }
                }
                _ => {}
            }

            if app.should_quit {
                break;
            }
        }
        Ok(())
    })();
    ratatui::restore();
    outcome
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

    #[test]
    fn applies_a_completed_transcription() {
        let mut app = app_with(2);
        app.apply(WorkerMsg::Done {
            msg_id: "m0".into(),
            text: "olá".into(),
        });
        assert_eq!(app.preview.as_deref(), Some("olá"));
        assert!(matches!(app.status, Status::Idle));
    }

    #[test]
    fn applies_a_failed_transcription() {
        let mut app = app_with(2);
        app.apply(WorkerMsg::Failed {
            msg_id: "m0".into(),
            error: "media unavailable".into(),
        });
        assert!(matches!(app.status, Status::Failed(_)));
    }

    #[test]
    fn shows_a_cached_transcript_on_selection() {
        let dir = tempfile::tempdir().unwrap();
        let cache = crate::cache::Cache::open_at(dir.path()).unwrap();
        cache.put_transcript("m1", "c", "turbo", "pt", "texto", 1).unwrap();

        let mut app = app_with(2);
        app.select_next();
        app.refresh_preview(&cache, "turbo", "pt");
        assert_eq!(app.preview.as_deref(), Some("texto"));
    }

    #[test]
    fn shows_no_preview_when_nothing_is_cached() {
        let dir = tempfile::tempdir().unwrap();
        let cache = crate::cache::Cache::open_at(dir.path()).unwrap();
        let mut app = app_with(2);
        app.refresh_preview(&cache, "turbo", "pt");
        assert_eq!(app.preview, None);
    }
}
