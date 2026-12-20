// `runs --dash`: a live board of every run, refreshed every second.

use std::collections::HashMap;
use std::process::Command;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState};
use ratatui::Frame;

use crate::control;
use crate::store::{self, Run, Status};
use crate::usage::{self, Live};

const REFRESH_EVERY: Duration = Duration::from_secs(1);

struct Dash {
    runs: Vec<Run>,
    table: TableState,
    /// The selected run's id, so the selection survives refreshes.
    selected_id: Option<u32>,
    show_finished: bool,
    /// A kill waiting for y/n.
    confirm_kill: Option<u32>,
    /// Running runs' current usage, and the CPU % since the previous refresh.
    live: HashMap<u32, (Live, Option<f64>)>,
    last_sample: Instant,
    /// Running runs' GPU use; None when there's no nvidia-smi (then the column is hidden).
    gpu: Option<HashMap<u32, usage::Gpu>>,
    /// A note being typed: the run's id and the text so far.
    editing_note: Option<(u32, String)>,
    message: String,
    quit: bool,
}

pub fn run() -> std::io::Result<()> {
    let mut dash = Dash {
        runs: Vec::new(),
        table: TableState::default(),
        selected_id: None,
        show_finished: true,
        confirm_kill: None,
        editing_note: None,
        live: HashMap::new(),
        last_sample: Instant::now(),
        gpu: None,
        message: String::new(),
        quit: false,
    };
    dash.refresh();
    let mut terminal = ratatui::init();
    let mut last_refresh = Instant::now();

    let result = loop {
        if let Err(error) = terminal.draw(|frame| draw(frame, &mut dash)) {
            break Err(error);
        }
        if dash.quit {
            break Ok(());
        }
        if event::poll(Duration::from_millis(250))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press {
                    if let Some(mut command) = dash.handle_key(key.code, key.modifiers) {
                        // Hand the terminal to tmux or less, then take it back.
                        ratatui::restore();
                        run_ignoring_ctrl_c(&mut command);
                        terminal = ratatui::init();
                        terminal.clear()?;
                        dash.refresh();
                    }
                }
            }
        }
        if last_refresh.elapsed() >= REFRESH_EVERY {
            dash.refresh();
            last_refresh = Instant::now();
        }
    };
    ratatui::restore();
    result
}

/// Runs less or tmux attach in the terminal. They share the dashboard's process group, so a Ctrl-C
/// meant for them (less needs one to stop following a log) would also kill the dashboard: ignore it
/// here meanwhile, and give the command default handling back.
fn run_ignoring_ctrl_c(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        command.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    let _ = command.status();
    unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
}

impl Dash {
    fn refresh(&mut self) {
        self.runs = store::load_all();
        let table = usage::processes();
        let mut live = HashMap::new();
        // Which run each process belongs to, for the GPU column.
        let mut owner: HashMap<i32, i32> = HashMap::new();
        for run in self.runs.iter().filter(|run| run.status() == Status::Running) {
            let Some(pid) = run.pid else { continue };
            let members = usage::tree(&table, pid as i32);
            owner.extend(members.iter().map(|member| (*member, run.id as i32)));
            let now = usage::total(&table, &members);
            // CPU % since the last refresh: CPU seconds used since then / seconds passed. With no
            // earlier reading (the dashboard just opened), the average since the run started; when
            // refreshes come too close together to measure, the previous value.
            let since_last = self.last_sample.elapsed().as_secs_f64();
            let percent = match self.live.get(&run.id) {
                Some((before, _)) if since_last > 0.2 => {
                    Some(100.0 * (now.cpu_seconds - before.cpu_seconds).max(0.0) / since_last)
                }
                Some((_, previous)) => *previous,
                None => {
                    let running_for = (chrono::Local::now() - run.started).num_milliseconds() as f64 / 1000.0;
                    (running_for > 0.0).then(|| 100.0 * now.cpu_seconds / running_for)
                }
            };
            live.insert(run.id, (now, percent));
        }
        self.live = live;
        // nvidia-smi takes a moment, so only ask while something is running.
        self.gpu = if self.live.is_empty() {
            self.runs.iter().any(|run| run.gpus.is_some()).then(HashMap::new)
        } else {
            usage::gpu_use(None, |pid| owner.get(&pid).copied())
                .map(|by_run| by_run.into_iter().map(|(id, gpu)| (id as u32, gpu)).collect())
        };
        self.last_sample = Instant::now();
        self.restore_selection();
    }

    /// The GPU column: memory and utilization now for running runs, the peak memory for finished ones.
    fn gpu_cell(&self, run: &Run) -> String {
        match self.gpu.as_ref().and_then(|gpu| gpu.get(&run.id)) {
            Some(now) => match now.utilization {
                Some(busy) => format!("{} {busy}%", usage::format_memory(now.memory_mb * 1024)),
                None => usage::format_memory(now.memory_mb * 1024),
            },
            None => run.peak_gpu_memory_mb.map(|mb| usage::format_memory(mb * 1024)).unwrap_or_default(),
        }
    }

    /// The memory column: now for running runs, the peak for finished ones.
    fn memory(&self, run: &Run) -> String {
        match self.live.get(&run.id) {
            Some((now, _)) => usage::format_memory(now.memory_kb),
            None => run.peak_memory_kb.map(usage::format_memory).unwrap_or_default(),
        }
    }

    /// The CPU column, as % of one core: over the last second for running runs, the average for finished ones.
    fn cpu(&self, run: &Run) -> String {
        match self.live.get(&run.id) {
            Some((_, percent)) => percent.map(|p| format!("{p:.0}%")).unwrap_or_default(),
            None => match (run.cpu_seconds, run.ended) {
                (Some(cpu), Some(ended)) => {
                    usage::format_cpu(cpu, (ended - run.started).num_milliseconds() as f64 / 1000.0)
                }
                _ => String::new(),
            },
        }
    }

    fn visible(&self) -> Vec<&Run> {
        self.runs.iter().filter(|run| self.show_finished || run.status().is_active()).collect()
    }

    fn selected(&self) -> Option<&Run> {
        self.visible().get(self.table.selected()?).copied()
    }

    fn restore_selection(&mut self) {
        let visible = self.visible();
        let index = self
            .selected_id
            .and_then(|id| visible.iter().position(|run| run.id == id))
            .or(if visible.is_empty() { None } else { Some(0) });
        self.selected_id = index.map(|i| visible[i].id);
        self.table.select(index);
    }

    fn move_selection(&mut self, step: isize) {
        let count = self.visible().len();
        if count == 0 {
            return;
        }
        let index = (self.table.selected().unwrap_or(0) as isize + step).clamp(0, count as isize - 1) as usize;
        self.selected_id = Some(self.visible()[index].id);
        self.table.select(Some(index));
    }

    /// Returns a command to run in the terminal (attach, log), if the key asked for one.
    fn handle_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Option<Command> {
        if let Some((id, mut text)) = self.editing_note.take() {
            match code {
                KeyCode::Enter => {
                    self.message = control::set_note(id, &text).unwrap_or_else(|e| e);
                    self.refresh();
                }
                KeyCode::Esc => self.message = "note not changed".into(),
                KeyCode::Backspace => {
                    text.pop();
                    self.editing_note = Some((id, text));
                }
                KeyCode::Char(c) if !modifiers.contains(KeyModifiers::CONTROL) => {
                    text.push(c);
                    self.editing_note = Some((id, text));
                }
                _ => self.editing_note = Some((id, text)),
            }
            return None;
        }
        if let Some(id) = self.confirm_kill.take() {
            self.message = match code {
                KeyCode::Char('y') => control::kill(id, false).unwrap_or_else(|e| e),
                KeyCode::Char('Y') => control::kill(id, true).unwrap_or_else(|e| e),
                _ => "not killed".into(),
            };
            self.refresh();
            return None;
        }
        self.message.clear();
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Char('f') => {
                self.show_finished = !self.show_finished;
                self.restore_selection();
            }
            KeyCode::Enter | KeyCode::Char('a') => {
                let run = self.selected()?;
                match control::attach_command(run) {
                    Ok(command) => return Some(command),
                    Err(error) => self.message = error,
                }
            }
            KeyCode::Char('l') => {
                let run = self.selected()?;
                match control::log_command(run) {
                    Ok(command) => return Some(command),
                    Err(error) => self.message = error,
                }
            }
            KeyCode::Char('n') => {
                let run = self.selected()?;
                self.editing_note = Some((run.id, run.note.clone().unwrap_or_default()));
            }
            KeyCode::Char('x') => {
                let run = self.selected()?;
                let (id, running) = (run.id, run.status() == Status::Running);
                if running {
                    self.confirm_kill = Some(id);
                    self.message = format!("kill run {id}? y = TERM, Y = KILL (force), anything else = no");
                } else {
                    self.message = format!("run {id} isn't running");
                }
            }
            KeyCode::Char('d') => {
                let id = self.selected()?.id;
                self.message = control::remove(id).unwrap_or_else(|e| e);
                self.refresh();
            }
            _ => {}
        }
        None
    }
}

fn draw(frame: &mut Frame, dash: &mut Dash) {
    let [header, table, details, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Percentage(45),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let running = dash.runs.iter().filter(|run| run.status() == Status::Running).count();
    let failed = dash.runs.iter().filter(|run| matches!(run.status(), Status::Failed(_) | Status::Lost)).count();
    frame.render_widget(
        Line::from(vec![
            Span::from(" runs ").bold().reversed(),
            Span::raw("  "),
            Span::styled(format!("{running} running"), status_style(&Status::Running)),
            Span::raw(" · "),
            Span::styled(format!("{failed} failed or lost"), status_style(&Status::Failed(1))),
            Span::raw(format!(" · {} total", dash.runs.len())).dim(),
        ]),
        header,
    );

    let rows: Vec<Row> = dash
        .visible()
        .iter()
        .map(|run| {
            let status = run.status();
            Row::new(vec![
                Cell::from(run.id.to_string()),
                Cell::from(status.label()).style(status_style(&status)),
                Cell::from(Line::from(vec![
                    Span::raw(run.title()),
                    Span::raw(run.note.as_ref().map(|note| format!("  # {note}")).unwrap_or_default()).cyan(),
                ])),
                Cell::from(control::where_from(run)),
                Cell::from(run.started.format("%b %d %H:%M").to_string()),
                Cell::from(control::duration(run)),
                Cell::from(dash.memory(run)),
                Cell::from(dash.cpu(run)),
                Cell::from(dash.gpu_cell(run)),
            ])
        })
        .collect();
    let widths = [
        Constraint::Length(5),
        Constraint::Length(14),
        Constraint::Fill(1),
        Constraint::Length(26),
        Constraint::Length(13),
        Constraint::Length(8),
        Constraint::Length(8),
        Constraint::Length(6),
        Constraint::Length(if dash.gpu.is_some() { 13 } else { 0 }),
    ];
    let table_widget = Table::new(rows, widths)
        .header(Row::new(["id", "status", "command", "repo@commit", "started", "time", "memory", "cpu", "gpu"]).style(Style::new().bold().dim()))
        .row_highlight_style(Style::new().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
        .highlight_symbol("▶ ")
        .block(Block::new().borders(Borders::BOTTOM).border_style(Style::new().dim()));
    frame.render_stateful_widget(table_widget, table, &mut dash.table);

    if let Some(run) = dash.selected().cloned() {
        let label = |text: &str| Span::styled(format!("{text:<8}"), Style::new().dim());
        let mut lines = vec![
            Line::from(vec![label("command"), Span::raw(run.command_line()).bold()]),
            Line::from(vec![label("dir"), Span::raw(run.cwd.clone()), Span::raw(format!("   on {}", run.host)).dim()]),
        ];
        if let Some(git) = &run.git {
            let mut git_line = vec![label("git"), Span::raw(git.commit.clone())];
            if let Some(branch) = &git.branch {
                git_line.push(Span::raw(format!(" ({branch})")));
            }
            if git.dirty {
                git_line.push(Span::raw("  + uncommitted changes, saved in diff.patch").yellow());
            }
            lines.push(Line::from(git_line));
        }
        let usage_line = match dash.live.get(&run.id) {
            Some((now, _)) => Some(format!(
                "now {} memory, {} CPU, {} process{}",
                usage::format_memory(now.memory_kb),
                dash.cpu(&run),
                now.processes,
                if now.processes == 1 { "" } else { "es" }
            )),
            None => run.cpu_seconds.map(|cpu| {
                format!(
                    "peak {} memory (largest process), {} CPU time (average {} of one core)",
                    usage::format_memory(run.peak_memory_kb.unwrap_or(0)),
                    control::format_seconds(cpu as i64),
                    dash.cpu(&run)
                )
            }),
        };
        if let Some(text) = usage_line {
            lines.push(Line::from(vec![label("usage"), Span::raw(text)]));
        }
        let gpu_line = match dash.gpu.as_ref().and_then(|gpu| gpu.get(&run.id)) {
            Some(now) => Some(format!(
                "now {} on {}{}",
                usage::format_memory(now.memory_mb * 1024),
                usage::format_gpus(&now.gpus),
                now.utilization.map(|u| format!(", {u}% busy (the whole GPU, anyone's work)")).unwrap_or_default()
            )),
            None => run.peak_gpu_memory_mb.map(|mb| {
                let gpus = run.gpus.clone().unwrap_or_default().into_iter().collect();
                format!("peak {} on {} (sampled every 2 s)", usage::format_memory(mb * 1024), usage::format_gpus(&gpus))
            }),
        };
        if let Some(text) = gpu_line {
            lines.push(Line::from(vec![label("gpu"), Span::raw(text)]));
        }
        if let Some(note) = &run.note {
            lines.push(Line::from(vec![label("note"), Span::raw(note.clone()).cyan()]));
        }
        if let Some(original) = run.rerun_of {
            let how = match &run.worktree {
                Some(worktree) => format!("rerun of {original}, with its exact code (worktree {})", worktree.path),
                None => format!("rerun of {original}"),
            };
            lines.push(Line::from(vec![label("rerun"), Span::raw(how)]));
        }
        lines.push(Line::from(vec![label("log"), Span::raw(run.log_path().display().to_string()).dim()]));
        lines.push(Line::raw(""));
        let room = (details.height as usize).saturating_sub(lines.len());
        for line in control::log_tail(&run, room) {
            lines.push(Line::raw(line));
        }
        frame.render_widget(Paragraph::new(Text::from(lines)), details);
    } else {
        frame.render_widget(Paragraph::new("No runs yet. Start one with: runs -- <command>").dim(), details);
    }

    let footer_line = if let Some((id, text)) = &dash.editing_note {
        Line::from(vec![
            Span::raw(format!(" note for run {id}: ")).bold(),
            Span::raw(format!("{text}█")),
            Span::raw("   enter save · esc cancel · empty removes it").dim(),
        ])
    } else if !dash.message.is_empty() {
        Line::from(dash.message.clone()).yellow()
    } else {
        let keys = [
            ("↑↓", "move"),
            ("enter", "attach"),
            ("l", "log"),
            ("n", "note"),
            ("x", "kill"),
            ("d", "delete record"),
            ("f", "show/hide finished"),
            ("q", "quit"),
        ];
        Line::from(
            keys.iter()
                .flat_map(|(key, what)| [Span::raw(format!(" {key} ")).bold(), Span::raw(format!("{what} ")).dim()])
                .collect::<Vec<_>>(),
        )
    };
    frame.render_widget(footer_line, footer);
}

fn status_style(status: &Status) -> Style {
    match status {
        Status::Starting | Status::Running => Style::new().fg(Color::Yellow),
        Status::Done => Style::new().fg(Color::Green),
        Status::Failed(_) | Status::Lost => Style::new().fg(Color::Red).bold(),
        Status::Killed(_) => Style::new().fg(Color::Magenta),
        Status::OtherHost => Style::new().dim(),
    }
}
