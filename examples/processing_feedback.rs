//! Preview worktree creation and compare three simulated processing indicators.
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal, Frame,
    layout::{Constraint, Layout},
    style::{Color, Stylize},
    text::Line,
    widgets::{Block, Paragraph},
};
use std::{
    io,
    time::{Duration, Instant},
};

const SOURCES: [&str; 4] = ["api", "cli", "docs", "web"];
const FINISH_MS: [u128; 4] = [1400, 3600, 4400, 6500];
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

const WORKTREE_MODE: usize = 3;
const WORKTREE_STEPS: [(&str, &str, &str, u128); 3] = [
    (
        "Check branch and destination",
        "Checking branch and destination…",
        "Checked branch and destination",
        1500,
    ),
    (
        "Create worktree",
        "Creating worktree…",
        "Created worktree",
        7500,
    ),
    (
        "Verify checkout",
        "Verifying checkout…",
        "Verified checkout",
        9500,
    ),
];

fn draw_worktree(frame: &mut Frame, elapsed: Duration) {
    let inner = tracr::modal::shell(frame, "Create worktree", 72, 18);
    let [content, help] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    let ms = elapsed.as_millis();
    let step = WORKTREE_STEPS.iter().take_while(|s| ms >= s.3).count();
    let spinner = SPINNER[(ms / 100 % SPINNER.len() as u128) as usize];
    let mut rows = vec![
        Line::from("Source           ~/Projects/Based.Tracr"),
        Line::from("Starting commit  35b0f31  Merge feature focused-view-folder"),
        Line::default(),
        Line::from("New branch       search-preview"),
        Line::from("Destination      .worktrees/search-preview"),
        Line::default(),
    ];
    for (i, &(queued, active, finished, _)) in WORKTREE_STEPS.iter().enumerate() {
        rows.push(if i < step {
            Line::from(format!("✓  {finished}").green())
        } else if i == step {
            Line::from(format!("{spinner}  {active}   {}s", elapsed.as_secs()).cyan())
        } else {
            Line::from(format!("   {queued}").dim())
        });
    }
    rows.push(Line::default());
    rows.push(Line::from(if step == WORKTREE_STEPS.len() {
        "Worktree ready."
    } else {
        "Cancellation is disabled during creation."
    }));
    frame.render_widget(Paragraph::new(rows), content);
    frame.render_widget("r replay · 1–3 compare · q quit", help);
}

fn draw(frame: &mut Frame, mode: usize, elapsed: Duration, details: bool) {
    if mode == WORKTREE_MODE {
        draw_worktree(frame, elapsed);
        return;
    }
    let [tabs, body, status, help] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    let mut choices = Line::default();
    for (i, label) in ["1 Spinner", "2 Progress", "3 Background"]
        .iter()
        .enumerate()
    {
        choices.push_span(if i == mode {
            label.cyan().bold()
        } else {
            label.dim()
        });
        choices.push_span("   ");
    }
    frame.render_widget(choices, tabs);
    let ms = elapsed.as_millis();
    let done = FINISH_MS.iter().take_while(|&&end| ms >= end).count();
    let complete = done == SOURCES.len();
    let spinner = SPINNER[(ms / 100 % SPINNER.len() as u128) as usize];
    let mut rows = Vec::new();
    match mode {
        0 if !complete => rows.push(format!("{spinner} Scanning repositories…")),
        1 if !complete => rows.push(format!(
            "Scanning repositories  [{}{}]  {done}/4",
            "━".repeat(done * 3),
            "·".repeat((4 - done) * 3)
        )),
        _ => {}
    }
    if mode == 2 && details {
        for (i, source) in SOURCES.iter().enumerate() {
            rows.push(if i < done {
                format!("✓ {source}  complete")
            } else {
                format!("{spinner} {source}  scanning")
            });
        }
    } else {
        for source in &SOURCES[..done] {
            rows.push(format!("✓ {source}"));
        }
    }
    let title = if mode == 2 && details {
        " Background tasks "
    } else {
        " Repositories "
    };
    frame.render_widget(
        Paragraph::new(rows.join("\n")).block(Block::bordered().title(title)),
        body,
    );
    let summary = if complete {
        String::from("Scan complete · 4 repositories")
    } else if mode == 2 {
        format!("{spinner} {} scans running · d details", 4 - done)
    } else {
        String::new()
    };
    frame.render_widget(Paragraph::new(summary).fg(Color::Cyan), status);
    frame.render_widget("w worktree   1–3 switch   r replay   q quit", help);
}

fn run(terminal: &mut DefaultTerminal) -> io::Result<()> {
    let mut mode = WORKTREE_MODE;
    let mut details = false;
    let mut started = Instant::now();
    loop {
        let elapsed = started.elapsed();
        terminal.draw(|frame| draw(frame, mode, elapsed, details))?;
        let end = if mode == WORKTREE_MODE {
            WORKTREE_STEPS[2].3
        } else {
            FINISH_MS[3]
        };
        if elapsed.as_millis() < end && !event::poll(Duration::from_millis(100))? {
            continue;
        }
        if let Event::Key(key) = event::read()? {
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(());
                }
                KeyCode::Char(c @ '1'..='3') => {
                    mode = (c as u8 - b'1') as usize;
                    details = false;
                    started = Instant::now();
                }
                KeyCode::Char('w') => {
                    mode = WORKTREE_MODE;
                    started = Instant::now();
                }
                KeyCode::Char('r') => started = Instant::now(),
                KeyCode::Char('d') if mode == 2 => details = !details,
                _ => {}
            }
        }
    }
}

fn main() -> io::Result<()> {
    let mut terminal = ratatui::init();
    let result = run(&mut terminal);
    ratatui::restore();
    result
}
