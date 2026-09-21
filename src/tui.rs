use crate::cache::Cache;
use crate::model::VoiceNote;
use crate::transcribe::Transcriber;
use crate::wa_store::NoteSource;
use anyhow::Result;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, MouseButton,
    MouseEventKind,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Text;
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

const REFRESH_DEBOUNCE: Duration = Duration::from_millis(400);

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
    pub in_flight: HashSet<String>,
    pub failed: HashMap<String, String>,
    pub fatal: Option<String>,
    pub selection: Option<Selection>,
    pub should_quit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Selection {
    pub anchor: Position,
    pub head: Position,
}

impl App {
    pub fn new(notes: Vec<VoiceNote>) -> Self {
        Self {
            notes,
            selected: 0,
            filter: String::new(),
            filtering: false,
            preview: None,
            in_flight: HashSet::new(),
            failed: HashMap::new(),
            fatal: None,
            selection: None,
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

    pub fn reload(&mut self, notes: Vec<VoiceNote>, keep_selected: Option<String>) {
        self.notes = notes;
        let restored =
            keep_selected.and_then(|id| self.visible().iter().position(|n| n.msg_id == id));
        let len = self.visible().len();
        self.selected = restored.unwrap_or_else(|| self.selected.min(len.saturating_sub(1)));
    }

    pub fn refresh_preview(&mut self, cache: &crate::cache::Cache, model: &str, language: &str) {
        let preview = self
            .current()
            .and_then(|n| cache.get_transcript(&n.msg_id, &n.chat_jid, model, language).ok())
            .flatten();
        if preview != self.preview {
            self.selection = None;
        }
        self.preview = preview;
    }

    pub fn display_status(&self) -> Status {
        if let Some(e) = &self.fatal {
            return Status::Failed(e.clone());
        }
        if let Some(n) = self.current() {
            if self.in_flight.contains(&n.msg_id) {
                return Status::Working;
            }
            if let Some(e) = self.failed.get(&n.msg_id) {
                return Status::Failed(e.clone());
            }
        }
        Status::Idle
    }

    pub fn should_dispatch(&self, note: &VoiceNote, force: bool) -> bool {
        force || !self.in_flight.contains(&note.msg_id)
    }

    pub fn rows(
        &self,
        cached: &HashSet<String>,
        durations: &HashMap<String, f64>,
        width: usize,
    ) -> Vec<String> {
        let name_col = width.saturating_sub(26);
        self.visible()
            .iter()
            .map(|n| {
                let when = chrono::DateTime::from_timestamp(n.timestamp, 0)
                    .map(|d| d.format("%d %b %H:%M").to_string())
                    .unwrap_or_else(|| "-".into());
                let dur = match durations.get(&n.msg_id) {
                    Some(secs) => crate::model::format_duration(*secs),
                    None => format!(
                        "~{}",
                        crate::model::format_duration(crate::model::estimate_duration_secs(n.file_length))
                    ),
                };
                let mark = if self.failed.contains_key(&n.msg_id) {
                    "⚠"
                } else if cached.contains(&n.msg_id) {
                    "✓"
                } else {
                    " "
                };
                format!("{:<16} {} {:>6} {}", when, fit(&n.label(), name_col), dur, mark)
            })
            .collect()
    }
}

fn fit(s: &str, width: usize) -> String {
    let count = s.chars().count();
    if count <= width {
        return format!("{s:<width$}");
    }
    match width {
        0 => String::new(),
        1 => "…".into(),
        _ => s.chars().take(width - 1).chain(['…']).collect(),
    }
}

impl Selection {
    fn rows(self, pane: Rect) -> Vec<(u16, std::ops::Range<u16>)> {
        let (start, end) = if (self.anchor.y, self.anchor.x) <= (self.head.y, self.head.x) {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        };
        (start.y..=end.y)
            .map(|y| {
                let from = if y == start.y { start.x } else { pane.left() };
                let to = if y == end.y { end.x + 1 } else { pane.right() };
                (y, from..to)
            })
            .collect()
    }
}

impl App {
    pub fn start_selection(&mut self, at: Position, pane: Rect) {
        self.selection = pane.contains(at).then_some(Selection { anchor: at, head: at });
    }

    pub fn extend_selection(&mut self, to: Position, pane: Rect) {
        if let Some(sel) = &mut self.selection {
            sel.head = Position::new(
                to.x.min(pane.right().saturating_sub(1)).max(pane.left()),
                to.y.min(pane.bottom().saturating_sub(1)).max(pane.top()),
            );
        }
    }

    pub fn finish_selection(&mut self) -> Option<Selection> {
        let sel = self.selection.filter(|s| s.anchor != s.head);
        if sel.is_none() {
            self.selection = None;
        }
        sel
    }
}

pub fn selected_text(screen: &Buffer, pane: Rect, sel: Selection) -> String {
    sel.rows(pane)
        .into_iter()
        .map(|(y, xs)| {
            xs.filter_map(|x| screen.cell((x, y)).map(|c| c.symbol()))
                .collect::<String>()
                .trim()
                .to_string()
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn panes(area: Rect) -> (Rect, Rect, Rect) {
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(area);

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(outer[0]);

    (panes[0], panes[1], outer[1])
}

pub fn transcript_area(area: Rect) -> Rect {
    panes(area).1.inner(Margin::new(1, 1))
}

fn copy_to_clipboard(text: String) {
    if let Ok(mut cb) = arboard::Clipboard::new() {
        let _ = cb.set_text(text);
    }
}

pub enum Job {
    Transcribe { note: VoiceNote, force: bool },
}

pub enum WorkerMsg {
    Done { msg_id: String, text: String, duration_secs: f64 },
    Failed { msg_id: String, error: String },
}

impl App {
    pub fn apply(&mut self, msg: WorkerMsg) {
        match msg {
            WorkerMsg::Done { msg_id, text, .. } => {
                self.in_flight.remove(&msg_id);
                self.failed.remove(&msg_id);
                if self.current().map(|n| n.msg_id) == Some(msg_id) {
                    self.preview = Some(text);
                    self.selection = None;
                }
            }
            WorkerMsg::Failed { msg_id, error } => {
                if msg_id.is_empty() {
                    self.fatal = Some(error);
                    return;
                }
                self.in_flight.remove(&msg_id);
                self.failed.insert(msg_id, error);
            }
        }
    }
}

pub fn draw(f: &mut Frame, app: &App, cached: &HashSet<String>, durations: &HashMap<String, f64>) {
    let (list_pane, transcript_pane, help_line) = panes(f.area());

    let list_width = list_pane.width.saturating_sub(2) as usize;
    let items: Vec<ListItem> =
        app.rows(cached, durations, list_width).into_iter().map(ListItem::new).collect();
    let mut state = ListState::default();
    state.select(Some(app.selected));
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(format!(
            " wavo — {} voice notes ",
            app.notes.len()
        )))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));
    f.render_stateful_widget(list, list_pane, &mut state);

    let title = app
        .current()
        .map(|n| format!(" {} ", n.label()))
        .unwrap_or_else(|| " — ".into());
    let body = match app.display_status() {
        Status::Working => "transcribing…".to_string(),
        Status::Failed(e) => e,
        Status::Idle => app
            .preview
            .clone()
            .unwrap_or_else(|| "Press ⏎ to transcribe".into()),
    };
    f.render_widget(
        Paragraph::new(Text::from(body))
            .wrap(Wrap { trim: true })
            .block(Block::default().borders(Borders::ALL).title(title)),
        transcript_pane,
    );
    if let Some(sel) = app.selection {
        let highlight = Style::default().add_modifier(Modifier::REVERSED);
        for (y, xs) in sel.rows(transcript_area(f.area())) {
            for x in xs {
                if let Some(cell) = f.buffer_mut().cell_mut((x, y)) {
                    cell.set_style(highlight);
                }
            }
        }
    }

    let help = if app.filtering {
        format!("filter: {}", app.filter)
    } else {
        "↑↓ move   ⏎ transcribe   / filter   y copy   r re-transcribe   R refresh   q quit".into()
    };
    f.render_widget(Paragraph::new(help), help_line);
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
            let result = (|| -> Result<(String, f64)> {
                if !force {
                    if let Some(t) = cache.get_transcript(&note.msg_id, &note.chat_jid, &model, &language)? {
                        let secs = cache
                            .get_audio(&note.msg_id, &note.chat_jid)?
                            .and_then(|a| a.duration_secs)
                            .unwrap_or_else(|| crate::model::estimate_duration_secs(note.file_length));
                        return Ok((t, secs));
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
                Ok((text, secs))
            })();

            let _ = match result {
                Ok((text, duration_secs)) => out.send(WorkerMsg::Done { msg_id, text, duration_secs }),
                Err(e) => out.send(WorkerMsg::Failed { msg_id, error: e.to_string() }),
            };
        }
    });
}

fn start_watcher(db_path: PathBuf, tx: Sender<()>) -> Option<RecommendedWatcher> {
    let dir = db_path.parent()?.to_path_buf();
    let prefix = db_path.file_name()?.to_str()?.to_string();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(event) = res {
            let touches_db = event.paths.iter().any(|p| {
                p.file_name()
                    .and_then(|f| f.to_str())
                    .is_some_and(|f| f.starts_with(&prefix))
            });
            if touches_db {
                let _ = tx.send(());
            }
        }
    })
    .ok()?;
    watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;
    Some(watcher)
}

fn reload(
    app: &mut App,
    source: &NoteSource,
    cached: &mut HashSet<String>,
    durations: &mut HashMap<String, f64>,
    cache: &Cache,
    model: &str,
    language: &str,
) {
    let notes = match source.load() {
        Ok(n) => n,
        Err(_) => return,
    };
    let keep = app.current().map(|n| n.msg_id);
    let known: HashSet<String> = app.notes.iter().map(|n| n.msg_id.clone()).collect();
    for n in &notes {
        if known.contains(&n.msg_id) {
            continue;
        }
        if cache
            .get_transcript(&n.msg_id, &n.chat_jid, model, language)
            .ok()
            .flatten()
            .is_some()
        {
            cached.insert(n.msg_id.clone());
        }
        if let Some(d) = cache
            .get_audio(&n.msg_id, &n.chat_jid)
            .ok()
            .flatten()
            .and_then(|a| a.duration_secs)
        {
            durations.insert(n.msg_id.clone(), d);
        }
    }
    app.reload(notes, keep);
    app.refresh_preview(cache, model, language);
}

pub fn run(
    mut app: App,
    jobs: Sender<Job>,
    results: Receiver<WorkerMsg>,
    mut cached: HashSet<String>,
    mut durations: HashMap<String, f64>,
    cache: Cache,
    model: String,
    language: String,
    source: NoteSource,
) -> Result<()> {
    let (watch_tx, watch_rx) = channel::<()>();
    let _watcher = start_watcher(source.db_path(), watch_tx);
    let mut dirty_since: Option<Instant> = None;

    let mut terminal = ratatui::init();
    let outcome = (|| -> Result<()> {
        crossterm::execute!(std::io::stdout(), EnableMouseCapture)?;
        loop {
            let frame = terminal.draw(|f| draw(f, &app, &cached, &durations))?;
            let pane = transcript_area(frame.area);
            let screen = frame.buffer;

            while let Ok(msg) = results.try_recv() {
                if let WorkerMsg::Done { msg_id, duration_secs, .. } = &msg {
                    cached.insert(msg_id.clone());
                    durations.insert(msg_id.clone(), *duration_secs);
                }
                app.apply(msg);
            }

            if watch_rx.try_iter().count() > 0 {
                dirty_since = Some(Instant::now());
            }
            if dirty_since.is_some_and(|t| t.elapsed() >= REFRESH_DEBOUNCE) {
                reload(&mut app, &source, &mut cached, &mut durations, &cache, &model, &language);
                dirty_since = None;
            }

            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            let key = match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => key,
                Event::Mouse(mouse) => {
                    let at = Position::new(mouse.column, mouse.row);
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => app.start_selection(at, pane),
                        MouseEventKind::Drag(MouseButton::Left) => app.extend_selection(at, pane),
                        MouseEventKind::Up(MouseButton::Left) => {
                            if let Some(sel) = app.finish_selection() {
                                copy_to_clipboard(selected_text(screen, pane, sel));
                            }
                        }
                        MouseEventKind::ScrollDown => {
                            app.select_next();
                            app.refresh_preview(&cache, &model, &language);
                        }
                        MouseEventKind::ScrollUp => {
                            app.select_prev();
                            app.refresh_preview(&cache, &model, &language);
                        }
                        _ => {}
                    }
                    continue;
                }
                Event::Resize(..) => {
                    app.selection = None;
                    continue;
                }
                _ => continue,
            };
            app.selection = None;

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
                KeyCode::Char('R') => {
                    reload(&mut app, &source, &mut cached, &mut durations, &cache, &model, &language);
                    dirty_since = None;
                }
                KeyCode::Char('y') => {
                    if let Some(text) = app.preview.clone() {
                        copy_to_clipboard(text);
                    }
                }
                KeyCode::Enter | KeyCode::Char('r') => {
                    if let Some(note) = app.current() {
                        let force = key.code == KeyCode::Char('r');
                        if app.should_dispatch(&note, force) {
                            app.in_flight.insert(note.msg_id.clone());
                            app.failed.remove(&note.msg_id);
                            app.preview = None;
                            let _ = jobs.send(Job::Transcribe { note, force });
                        }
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
    let _ = crossterm::execute!(std::io::stdout(), DisableMouseCapture);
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
        let rows = app.rows(&HashSet::new(), &HashMap::new(), 60);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains("Person 0"));
        assert!(rows[0].contains("~0:01"));
    }

    #[test]
    fn marks_rows_that_have_a_cached_transcript() {
        let app = app_with(2);
        let mut cached = HashSet::new();
        cached.insert("m0".to_string());
        let rows = app.rows(&cached, &HashMap::new(), 60);
        assert!(rows[0].contains('✓'));
        assert!(!rows[1].contains('✓'));
    }

    #[test]
    fn shows_exact_duration_without_a_tilde_when_known() {
        let app = app_with(2);
        let mut durations = HashMap::new();
        durations.insert("m0".to_string(), 7.0);
        let rows = app.rows(&HashSet::new(), &durations, 60);
        assert!(rows[0].contains("0:07"));
        assert!(!rows[0].contains("~0:07"));
        assert!(rows[1].contains("~0:01"));
    }

    #[test]
    fn marks_rows_whose_media_acquisition_failed() {
        let mut app = app_with(2);
        app.failed.insert("m0".to_string(), "audio unavailable".into());
        let rows = app.rows(&HashSet::new(), &HashMap::new(), 60);
        assert!(rows[0].contains('⚠'));
        assert!(!rows[1].contains('⚠'));
    }

    #[test]
    fn rows_fit_the_given_width_and_keep_the_mark_visible() {
        let app = app_with(1);
        let mut cached = HashSet::new();
        cached.insert("m0".to_string());
        let rows = app.rows(&cached, &HashMap::new(), 40);
        assert_eq!(rows[0].chars().count(), 40);
        assert!(rows[0].ends_with('✓'));
        assert!(rows[0].contains("~0:01"));
    }

    #[test]
    fn rows_truncate_a_long_name_so_the_duration_and_mark_stay_visible() {
        let mut app = app_with(1);
        app.notes[0].display_name = "A Very Long Contact Name That Overflows The Pane".into();
        let rows = app.rows(&HashSet::new(), &HashMap::new(), 40);
        assert_eq!(rows[0].chars().count(), 40);
        assert!(rows[0].contains('…'));
        assert!(rows[0].contains("~0:01"));
    }

    #[test]
    fn applies_a_completed_transcription() {
        let mut app = app_with(2);
        app.apply(WorkerMsg::Done {
            msg_id: "m0".into(),
            text: "olá".into(),
            duration_secs: 1.0,
        });
        assert_eq!(app.preview.as_deref(), Some("olá"));
        assert!(matches!(app.display_status(), Status::Idle));
    }

    #[test]
    fn applies_a_failed_transcription() {
        let mut app = app_with(2);
        app.apply(WorkerMsg::Failed {
            msg_id: "m0".into(),
            error: "media unavailable".into(),
        });
        assert!(matches!(app.display_status(), Status::Failed(_)));
    }

    #[test]
    fn ignores_a_result_for_a_note_that_is_no_longer_selected() {
        let mut app = app_with(3);
        app.select_next();
        app.preview = Some("current preview".into());
        app.apply(WorkerMsg::Done {
            msg_id: "m0".into(),
            text: "stale".into(),
            duration_secs: 1.0,
        });
        assert_eq!(app.preview.as_deref(), Some("current preview"));
    }

    #[test]
    fn a_worker_startup_failure_is_terminal_and_survives_cursor_movement() {
        let dir = tempfile::tempdir().unwrap();
        let cache = crate::cache::Cache::open_at(dir.path()).unwrap();

        let mut app = app_with(2);
        app.apply(WorkerMsg::Failed {
            msg_id: String::new(),
            error: "model load failed".into(),
        });
        app.select_next();
        app.refresh_preview(&cache, "turbo", "pt");
        assert!(matches!(app.display_status(), Status::Failed(_)));
    }

    #[test]
    fn shows_working_status_for_an_in_flight_note_even_after_navigating_away_and_back() {
        let mut app = app_with(3);
        app.in_flight.insert("m0".into());
        app.select_next();
        assert!(matches!(app.display_status(), Status::Idle));
        app.select_prev();
        assert!(matches!(app.display_status(), Status::Working));
    }

    #[test]
    fn does_not_dispatch_a_second_job_for_a_note_already_in_flight() {
        let mut app = app_with(1);
        let note = app.current().unwrap();
        assert!(app.should_dispatch(&note, false));
        app.in_flight.insert(note.msg_id.clone());
        assert!(!app.should_dispatch(&note, false));
        assert!(app.should_dispatch(&note, true));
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

    fn note(id: &str, name: &str) -> crate::model::VoiceNote {
        crate::model::VoiceNote {
            msg_id: id.into(),
            chat_jid: "c".into(),
            sender: "s".into(),
            timestamp: 0,
            filename: "f.ogg".into(),
            file_length: 2250,
            url: String::new(),
            media_key: vec![],
            file_sha256: vec![],
            file_enc_sha256: vec![],
            display_name: name.into(),
            group_name: None,
        }
    }

    #[test]
    #[ignore]
    fn the_watcher_signals_on_a_sqlite_write_to_the_db() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("messages.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA journal_mode=DELETE; CREATE TABLE messages (id TEXT);")
            .unwrap();

        let (tx, rx) = channel();
        let _watcher = super::start_watcher(db.clone(), tx).expect("watcher starts");
        std::thread::sleep(Duration::from_millis(300));

        conn.execute("INSERT INTO messages (id) VALUES ('x')", []).unwrap();

        let signal = rx.recv_timeout(Duration::from_secs(5));
        assert!(signal.is_ok(), "watcher did not signal on a sqlite write within 5s");
    }

    #[test]
    #[ignore]
    fn the_watcher_ignores_writes_to_sibling_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("messages.db");
        std::fs::write(&db, b"seed").unwrap();

        let (tx, rx) = channel();
        let _watcher = super::start_watcher(db.clone(), tx).expect("watcher starts");
        std::thread::sleep(Duration::from_millis(300));

        std::fs::write(dir.path().join("whatsapp.db"), b"noise").unwrap();

        let signal = rx.recv_timeout(Duration::from_millis(1500));
        assert!(signal.is_err(), "watcher should ignore sibling-file writes");
    }

    #[test]
    fn reload_keeps_the_cursor_on_the_same_note_when_new_notes_prepend() {
        let mut app = app_with(2);
        app.select_next();
        assert_eq!(app.current().unwrap().msg_id, "m1");

        app.reload(
            vec![note("new0", "Fresh"), note("m0", "Person 0"), note("m1", "Person 1")],
            Some("m1".into()),
        );

        assert_eq!(app.notes.len(), 3);
        assert_eq!(app.selected, 2);
        assert_eq!(app.current().unwrap().msg_id, "m1");
    }

    #[test]
    fn reload_clamps_the_selection_when_the_selected_note_disappears() {
        let mut app = app_with(3);
        app.select_next();
        app.select_next();
        assert_eq!(app.current().unwrap().msg_id, "m2");

        app.reload(vec![note("m0", "Person 0"), note("m1", "Person 1")], Some("m2".into()));

        assert_eq!(app.selected, 1);
        assert_eq!(app.current().unwrap().msg_id, "m1");
    }

    fn drawn(app: &App, width: u16, height: u16) -> (Buffer, Rect) {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        let frame = terminal.draw(|f| draw(f, app, &HashSet::new(), &HashMap::new())).unwrap();
        (frame.buffer.clone(), transcript_area(frame.area))
    }

    #[test]
    fn selecting_the_whole_transcript_pane_copies_only_the_transcript_as_one_line() {
        let mut app = app_with(5);
        let transcript = "um dois tres quatro cinco seis sete oito nove dez onze doze treze";
        app.preview = Some(transcript.into());
        let (screen, pane) = drawn(&app, 60, 12);

        app.start_selection(Position::new(pane.left(), pane.top()), pane);
        app.extend_selection(Position::new(pane.right() - 1, pane.bottom() - 1), pane);
        let sel = app.finish_selection().expect("a drag makes a selection");

        assert_eq!(selected_text(&screen, pane, sel), transcript);
    }

    #[test]
    fn a_backwards_drag_selects_from_the_head_to_the_anchor() {
        let screen = Buffer::with_lines(["abcdef", "ghijkl", "mnopqr"]);
        let pane = Rect::new(0, 0, 6, 3);
        let sel = Selection { anchor: Position::new(4, 1), head: Position::new(2, 0) };
        assert_eq!(selected_text(&screen, pane, sel), "cdef ghijk");
    }

    #[test]
    fn a_press_outside_the_transcript_pane_starts_no_selection() {
        let mut app = app_with(1);
        let pane = Rect::new(10, 1, 6, 3);
        app.start_selection(Position::new(2, 2), pane);
        assert_eq!(app.selection, None);
    }

    #[test]
    fn dragging_past_the_pane_edge_stops_at_the_edge() {
        let mut app = app_with(1);
        let pane = Rect::new(10, 1, 6, 3);
        app.start_selection(Position::new(12, 1), pane);
        app.extend_selection(Position::new(40, 20), pane);
        assert_eq!(app.selection.unwrap().head, Position::new(15, 3));
        app.extend_selection(Position::new(0, 0), pane);
        assert_eq!(app.selection.unwrap().head, Position::new(10, 1));
    }

    #[test]
    fn a_click_without_a_drag_copies_nothing_and_clears_the_selection() {
        let mut app = app_with(1);
        let pane = Rect::new(10, 1, 6, 3);
        app.start_selection(Position::new(12, 2), pane);
        assert_eq!(app.finish_selection(), None);
        assert_eq!(app.selection, None);
    }

    #[test]
    fn the_selection_is_highlighted_in_the_transcript_pane_only() {
        let mut app = app_with(5);
        app.preview = Some("um dois tres quatro cinco seis sete oito nove dez".into());
        let (_, pane) = drawn(&app, 60, 12);
        let row = pane.top() + 2;
        app.selection = Some(Selection {
            anchor: Position::new(pane.left(), row),
            head: Position::new(pane.left() + 3, row),
        });

        let (screen, _) = drawn(&app, 60, 12);

        assert!(screen[(pane.left() + 1, row)].modifier.contains(Modifier::REVERSED));
        assert!(!screen[(pane.left() + 5, row)].modifier.contains(Modifier::REVERSED));
        assert!(!screen[(1, row)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_new_transcript_for_the_current_note_clears_the_selection() {
        let mut app = app_with(1);
        app.selection = Some(Selection { anchor: Position::new(1, 1), head: Position::new(3, 1) });
        app.apply(WorkerMsg::Done { msg_id: "m0".into(), text: "novo".into(), duration_secs: 1.0 });
        assert_eq!(app.selection, None);
    }

    #[test]
    fn refreshing_an_unchanged_preview_keeps_the_selection() {
        let dir = tempfile::tempdir().unwrap();
        let cache = crate::cache::Cache::open_at(dir.path()).unwrap();
        cache.put_transcript("m0", "c", "turbo", "pt", "texto", 1).unwrap();
        let mut app = app_with(2);
        app.refresh_preview(&cache, "turbo", "pt");
        let sel = Selection { anchor: Position::new(1, 1), head: Position::new(3, 1) };
        app.selection = Some(sel);

        app.refresh_preview(&cache, "turbo", "pt");
        assert_eq!(app.selection, Some(sel));

        app.select_next();
        app.refresh_preview(&cache, "turbo", "pt");
        assert_eq!(app.selection, None);
    }

    #[test]
    fn reload_preserves_the_filter_and_the_in_flight_and_failed_state() {
        let mut app = app_with(2);
        app.filter = "Person 1".into();
        app.in_flight.insert("m0".into());
        app.failed.insert("m1".into(), "boom".into());

        app.reload(
            vec![note("new9", "Person 9"), note("m0", "Person 0"), note("m1", "Person 1")],
            None,
        );

        assert_eq!(app.filter, "Person 1");
        assert!(app.in_flight.contains("m0"));
        assert!(app.failed.contains_key("m1"));
        assert_eq!(app.visible().len(), 1);
        assert_eq!(app.visible()[0].msg_id, "m1");
    }
}
