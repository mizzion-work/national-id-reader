//! ratatui dashboard for the Thai ID bridge.
//!
//! Renders a live view of the server, the smart-card reader and a scrollable
//! activity log. Runs on a dedicated blocking thread; the HTTP server keeps
//! running on the tokio runtime and feeds this view through [`crate::activity`]
//! and the shared [`ReaderSnapshot`].

use std::io::{self, Stdout};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Frame;

use crate::activity::{self, Counters, Entry, Level};

/// Latest reader state, refreshed by a background poller in `main`.
#[derive(Clone, Default)]
pub struct ReaderSnapshot {
    /// `false` until the first poll completes, so the UI can show "detecting".
    pub initialized: bool,
    pub reader_connected: bool,
    pub card_present: bool,
    pub reader_name: Option<String>,
}

/// State handed to the dashboard thread.
pub struct Shared {
    pub addr: SocketAddr,
    pub reader: Arc<Mutex<ReaderSnapshot>>,
    /// Cleared when the server stops, so the dashboard exits with it.
    pub alive: Arc<AtomicBool>,
}

// Thai-flag inspired accent palette.
const ACCENT: Color = Color::Rgb(0x4C, 0x6F, 0xB0); // flag blue
const ACCENT_RED: Color = Color::Rgb(0xC8, 0x3A, 0x4B); // flag red
const OK: Color = Color::Rgb(0x4C, 0xC3, 0x8A);
const WARN: Color = Color::Rgb(0xE0, 0xB0, 0x4C);
const ERR: Color = Color::Rgb(0xE0, 0x6C, 0x6C);
const DIM: Color = Color::Rgb(0x8A, 0x92, 0xA6);

type Backend = CrosstermBackend<Stdout>;

/// Run the dashboard loop until the user quits or the server stops.
pub fn run(shared: Shared) -> io::Result<()> {
    let mut terminal = init_terminal()?;

    let start = Instant::now();
    let mut scroll: usize = 0;
    let mut follow = true;

    let result = loop {
        if !shared.alive.load(Ordering::SeqCst) {
            break Ok(());
        }

        let (entries, counters) = activity::global().snapshot();
        let reader = shared
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();

        if let Err(error) = terminal.draw(|frame| {
            render(
                frame, &shared, &reader, &entries, counters, start, &mut scroll, &mut follow,
            )
        }) {
            break Err(error);
        }

        if !event::poll(Duration::from_millis(200))? {
            continue;
        }

        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Char('q' | 'Q') | KeyCode::Esc => break Ok(()),
                    KeyCode::Char('c' | 'C') if ctrl => break Ok(()),
                    KeyCode::Char('c' | 'C') => {
                        activity::global().clear();
                        scroll = 0;
                        follow = true;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        follow = false;
                        scroll = scroll.saturating_sub(1);
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        scroll = scroll.saturating_add(1);
                    }
                    KeyCode::PageUp => {
                        follow = false;
                        scroll = scroll.saturating_sub(10);
                    }
                    KeyCode::PageDown => {
                        scroll = scroll.saturating_add(10);
                    }
                    KeyCode::Home => {
                        follow = false;
                        scroll = 0;
                    }
                    KeyCode::End => follow = true,
                    _ => {}
                }
            }
            _ => {}
        }
    };

    restore_terminal(&mut terminal)?;
    result
}

fn init_terminal() -> io::Result<Terminal<Backend>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;

    // Always leave the alternate screen and raw mode on panic, otherwise the
    // user's terminal would be left unusable.
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        original_hook(info);
    }));

    Terminal::new(CrosstermBackend::new(stdout))
}

fn restore_terminal(terminal: &mut Terminal<Backend>) -> io::Result<()> {
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render(
    frame: &mut Frame,
    shared: &Shared,
    reader: &ReaderSnapshot,
    entries: &[Entry],
    counters: Counters,
    start: Instant,
    scroll: &mut usize,
    follow: &mut bool,
) {
    let areas = Layout::vertical([
        Constraint::Length(3), // header banner
        Constraint::Length(6), // status panel
        Constraint::Min(4),    // activity log
        Constraint::Length(1), // footer
    ])
    .split(frame.area());

    render_header(frame, areas[0]);
    render_status(frame, areas[1], shared, reader, counters, start);
    render_activity(frame, areas[2], entries, scroll, follow);
    render_footer(frame, areas[3], *follow);
}

fn render_header(frame: &mut Frame, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT));

    let title = Line::from(vec![
        Span::styled("🇹🇭  ", Style::default()),
        Span::styled(
            "Thai National ID Reader",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  Local PC/SC Bridge  ", Style::default().fg(DIM)),
        Span::styled(
            concat!("v", env!("CARGO_PKG_VERSION")),
            Style::default().fg(ACCENT_RED),
        ),
    ])
    .alignment(Alignment::Center);

    frame.render_widget(Paragraph::new(title).block(block), area);
}

fn render_status(
    frame: &mut Frame,
    area: Rect,
    shared: &Shared,
    reader: &ReaderSnapshot,
    counters: Counters,
    start: Instant,
) {
    let label = |text: &str| Span::styled(format!("{text:<9}"), Style::default().fg(DIM));

    let server_line = Line::from(vec![
        label("Server"),
        dot(true),
        Span::styled("online   ", Style::default().fg(OK)),
        Span::styled(
            format!("http://{}", shared.addr),
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("   uptime {}", format_uptime(start.elapsed())),
            Style::default().fg(DIM),
        ),
    ]);

    let reader_line = if !reader.initialized {
        Line::from(vec![
            label("Reader"),
            dot_unknown(),
            Span::styled("detecting…", Style::default().fg(WARN)),
        ])
    } else if reader.reader_connected {
        let name = reader.reader_name.as_deref().unwrap_or("unknown reader");
        Line::from(vec![
            label("Reader"),
            dot(true),
            Span::styled("connected  ", Style::default().fg(OK)),
            Span::styled(name.to_owned(), Style::default().fg(Color::White)),
        ])
    } else {
        Line::from(vec![
            label("Reader"),
            dot(false),
            Span::styled("not detected", Style::default().fg(DIM)),
        ])
    };

    let card_line = if reader.initialized && reader.card_present {
        Line::from(vec![
            label("Card"),
            dot(true),
            Span::styled("present", Style::default().fg(OK)),
        ])
    } else {
        Line::from(vec![
            label("Card"),
            dot(false),
            Span::styled("waiting for card", Style::default().fg(DIM)),
        ])
    };

    let reads_line = Line::from(vec![
        label("Reads"),
        Span::styled("✓ ", Style::default().fg(OK)),
        Span::styled(
            format!("{} ok", counters.reads_ok),
            Style::default().fg(Color::White),
        ),
        Span::styled("   ✗ ", Style::default().fg(ERR)),
        Span::styled(
            format!("{} failed", counters.reads_failed),
            Style::default().fg(Color::White),
        ),
        Span::styled(
            format!(
                "     EMV ✓ {}  ✗ {}",
                counters.emv_ok, counters.emv_failed
            ),
            Style::default().fg(DIM),
        ),
    ]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(Span::styled(
            " Status ",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ));

    let body = Paragraph::new(vec![server_line, reader_line, card_line, reads_line]).block(block);
    frame.render_widget(body, area);
}

fn render_activity(
    frame: &mut Frame,
    area: Rect,
    entries: &[Entry],
    scroll: &mut usize,
    follow: &mut bool,
) {
    let view_height = area.height.saturating_sub(2) as usize; // account for borders
    let total = entries.len();
    let max_start = total.saturating_sub(view_height);

    if *follow {
        *scroll = max_start;
    } else {
        *scroll = (*scroll).min(max_start);
        if *scroll == max_start {
            *follow = true;
        }
    }

    let visible = entries
        .iter()
        .skip(*scroll)
        .take(view_height.max(1))
        .map(entry_line)
        .collect::<Vec<_>>();

    let lines = if visible.is_empty() {
        vec![Line::from(Span::styled(
            "  Waiting for activity… insert a card and read from the webpage.",
            Style::default().fg(DIM).add_modifier(Modifier::ITALIC),
        ))]
    } else {
        visible
    };

    let scrolled = *scroll > 0;
    let title = Line::from(vec![
        Span::styled(
            " Activity ",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("({total}) "), Style::default().fg(DIM)),
        if scrolled {
            Span::styled("▲ scrolled ", Style::default().fg(WARN))
        } else {
            Span::raw("")
        },
    ]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(ACCENT))
        .title(title);

    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn entry_line(entry: &Entry) -> Line<'static> {
    let color = match entry.level {
        Level::Info => ACCENT,
        Level::Success => OK,
        Level::Warn => WARN,
        Level::Error => ERR,
    };
    Line::from(vec![
        Span::styled(
            entry.time.format("%H:%M:%S").to_string(),
            Style::default().fg(DIM),
        ),
        Span::raw("  "),
        Span::styled(
            entry.level.label().to_owned(),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(entry.message.clone(), Style::default().fg(Color::White)),
    ])
}

fn render_footer(frame: &mut Frame, area: Rect, follow: bool) {
    let key = |k: &str| Span::styled(k.to_owned(), Style::default().fg(ACCENT).bold());
    let sep = || Span::styled("   ", Style::default().fg(DIM));

    let follow_hint = if follow {
        Span::styled("End following", Style::default().fg(OK))
    } else {
        Span::styled("End follow", Style::default().fg(DIM))
    };

    let line = Line::from(vec![
        Span::raw(" "),
        key("q"),
        Span::styled(" quit", Style::default().fg(DIM)),
        sep(),
        key("c"),
        Span::styled(" clear", Style::default().fg(DIM)),
        sep(),
        key("↑/↓"),
        Span::styled(" scroll", Style::default().fg(DIM)),
        sep(),
        follow_hint,
    ]);

    frame.render_widget(Paragraph::new(line), area);
}

fn dot(active: bool) -> Span<'static> {
    if active {
        Span::styled("● ", Style::default().fg(OK))
    } else {
        Span::styled("○ ", Style::default().fg(DIM))
    }
}

fn dot_unknown() -> Span<'static> {
    Span::styled("◍ ", Style::default().fg(WARN))
}

fn format_uptime(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        (seconds % 3600) / 60,
        seconds % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn renders_full_dashboard_without_panicking() {
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let shared = Shared {
            addr: "127.0.0.1:38500".parse().unwrap(),
            reader: Arc::new(Mutex::new(ReaderSnapshot {
                initialized: true,
                reader_connected: true,
                card_present: true,
                reader_name: Some("ACS ACR40U ICC Reader".to_owned()),
            })),
            alive: Arc::new(AtomicBool::new(true)),
        };
        let reader = shared.reader.lock().unwrap().clone();
        let counters = Counters {
            reads_ok: 3,
            reads_failed: 1,
            ..Counters::default()
        };
        let mut scroll = 0;
        let mut follow = true;

        terminal
            .draw(|frame| {
                render(
                    frame,
                    &shared,
                    &reader,
                    &[],
                    counters,
                    Instant::now(),
                    &mut scroll,
                    &mut follow,
                )
            })
            .unwrap();

        let text = buffer_text(&terminal);
        assert!(text.contains("Thai National ID Reader"));
        assert!(text.contains("Status"));
        assert!(text.contains("Activity"));
        assert!(text.contains("ACS ACR40U ICC Reader"));
        assert!(text.contains("3 ok"));
    }

    #[test]
    fn renders_in_a_tiny_area_without_panicking() {
        // Layout must survive an area smaller than the fixed-height panels.
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
        let shared = Shared {
            addr: "127.0.0.1:38500".parse().unwrap(),
            reader: Arc::new(Mutex::new(ReaderSnapshot::default())),
            alive: Arc::new(AtomicBool::new(true)),
        };
        let reader = shared.reader.lock().unwrap().clone();
        let mut scroll = 0;
        let mut follow = true;
        terminal
            .draw(|frame| {
                render(
                    frame,
                    &shared,
                    &reader,
                    &[],
                    Counters::default(),
                    Instant::now(),
                    &mut scroll,
                    &mut follow,
                )
            })
            .unwrap();
    }

    #[test]
    fn uptime_formats_hours_minutes_seconds() {
        assert_eq!(format_uptime(Duration::from_secs(0)), "00:00:00");
        assert_eq!(format_uptime(Duration::from_secs(3_661)), "01:01:01");
    }
}
