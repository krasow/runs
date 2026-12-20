// Doing things to runs: kill, attach, log, list, remove.

use std::process::Command;

use crate::launch::short;
use crate::store::{self, Run, Status};

/// Signals the run's whole process group, so child processes (srun, workers, ...) stop too.
pub fn kill(id: u32, force: bool) -> Result<String, String> {
    let run = store::load(id)?;
    match run.status() {
        Status::Running => {}
        Status::OtherHost => return Err(format!("run {id} is on {}; kill it there", run.host)),
        other => return Err(format!("run {id} isn't running ({})", other.label())),
    }
    let pid = run.pid.ok_or("run has no pid yet")? as libc::pid_t;
    let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
    // Signal the run's process group and, separately, everything the command started: MPI
    // launchers, for one, put their proxies and ranks in process groups of their own.
    // The runs wrapper (the command's parent) shares the group but must be spared: it records the
    // result, and unlike TERM, KILL can't be caught.
    let table = crate::usage::processes();
    let mut members = crate::usage::tree(&table, pid);
    let wrapper = table.iter().find(|process| process.pid == pid).map(|process| process.parent);
    // SAFETY: plain system calls on process ids we just checked belong to this run.
    let group = unsafe { libc::getpgid(pid) };
    if group > 0 {
        for process in &table {
            if Some(process.pid) != wrapper && unsafe { libc::getpgid(process.pid) } == group {
                members.insert(process.pid);
            }
        }
    }
    let mut signalled = false;
    for member in members {
        signalled |= unsafe { libc::kill(member, signal) } == 0;
    }
    if !signalled {
        return Err(format!("couldn't signal run {id}: {}", std::io::Error::last_os_error()));
    }
    let hint = if force { "" } else { " (if it doesn't stop, use --kill --force)" };
    Ok(format!("sent {} to run {id}{hint}", store::signal_name(signal)))
}

/// What attaching runs: switch to the window inside tmux, or attach the terminal to it.
pub fn attach_command(run: &Run) -> Result<Command, String> {
    if !run.status().is_active() {
        return Err(format!("run {} has finished; see its output with runs --log {}", run.id, run.id));
    }
    let mut command = Command::new("tmux");
    if std::env::var_os("TMUX").is_some() {
        command.args(["switch-client", "-t", &run.tmux_target()]);
    } else {
        command.args(["attach-session", "-t", &run.tmux_target()]);
    }
    Ok(command)
}

/// The log in a pager: following new output if the run is still going, else at the end.
pub fn log_command(run: &Run) -> Result<Command, String> {
    let log = run.log_path();
    if !log.exists() {
        return Err(format!("run {} has no output yet", run.id));
    }
    let mut command = Command::new("less");
    command.arg("-R").arg(if run.status().is_active() { "+F" } else { "+G" }).arg(log);
    Ok(command)
}

pub fn remove(id: u32) -> Result<String, String> {
    let run = store::load(id)?;
    if run.status().is_active() {
        return Err(format!("run {id} is still running; kill it first"));
    }
    run.delete()?;
    Ok(format!("removed run {id}"))
}

/// `runs --note ID TEXT`: sets the run's note; empty text removes it.
pub fn set_note(id: u32, text: &str) -> Result<String, String> {
    let text = text.trim();
    store::update(id, |run| run.note = (!text.is_empty()).then(|| text.to_string()))?;
    Ok(if text.is_empty() { format!("removed run {id}'s note") } else { format!("noted run {id}: {text}") })
}

/// Deletes every finished run's record (running ones are kept). Asks first unless `yes`.
pub fn clear(yes: bool) -> Result<String, String> {
    let finished: Vec<Run> = store::load_all().into_iter().filter(|run| !run.status().is_active()).collect();
    let kept = store::load_all().len() - finished.len();
    if finished.is_empty() {
        return Ok("no finished runs to clear".into());
    }
    if !yes {
        let ids: Vec<String> = finished.iter().rev().map(|run| run.id.to_string()).collect();
        print!("delete {} finished run(s) ({}), with their logs? [y/N] ", finished.len(), ids.join(", "));
        std::io::Write::flush(&mut std::io::stdout()).map_err(|e| e.to_string())?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
        if !matches!(answer.trim(), "y" | "Y" | "yes") {
            return Ok("nothing deleted".into());
        }
    }
    for run in &finished {
        run.delete()?;
    }
    let kept_note = if kept > 0 { format!("; kept {kept} still running") } else { String::new() };
    Ok(format!("deleted {} run(s){kept_note}", finished.len()))
}

/// One line per run: id, status, started, duration, repo@commit, command.
pub fn print_list() {
    for run in store::load_all() {
        println!(
            "{:>4}  {:<14} {}  {:>7}  {:<24} {}",
            run.id,
            run.status().label(),
            run.started.format("%b %d %H:%M"),
            duration(&run),
            where_from(&run),
            run.title(),
        );
        if let Some(note) = &run.note {
            println!("{:>4}  # {note}", "");
        }
    }
}

/// "rejected@1a2b3c4d+" (repo folder @ commit, + if there were uncommitted changes)
pub fn where_from(run: &Run) -> String {
    let folder = run.cwd.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    match &run.git {
        Some(git) => format!("{folder}@{}{}", short(&git.commit), if git.dirty { "+" } else { "" }),
        None => folder.to_string(),
    }
}

/// "3h12m", "45s"; running runs count up to now.
pub fn duration(run: &Run) -> String {
    let end = run.ended.unwrap_or_else(chrono::Local::now);
    format_seconds((end - run.started).num_seconds())
}

/// "45s", "3m05s", "3h12m", "2d04h"
pub fn format_seconds(seconds: i64) -> String {
    let seconds = seconds.max(0);
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m{:02}s", seconds / 60, seconds % 60),
        3600..=86399 => format!("{}h{:02}m", seconds / 3600, (seconds % 3600) / 60),
        _ => format!("{}d{:02}h", seconds / 86400, (seconds % 86400) / 3600),
    }
}

/// The last `count` lines of a log, without terminal color codes and with progress-bar
/// redraws (carriage returns) collapsed to their final state.
pub fn log_tail(run: &Run, count: usize) -> Vec<String> {
    let Ok(bytes) = std::fs::read(run.log_path()) else { return Vec::new() };
    let start = bytes.len().saturating_sub(64 * 1024);
    let text = String::from_utf8_lossy(&bytes[start..]);
    let lines: Vec<String> = text
        .lines()
        .map(|line| strip_escapes(line.rsplit('\r').find(|part| !part.is_empty()).unwrap_or("")))
        .collect();
    lines[lines.len().saturating_sub(count)..].to_vec()
}

fn strip_escapes(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // ESC [ ... letter  (colors, cursor movement)
            if chars.peek() == Some(&'[') {
                chars.next();
                while let Some(next) = chars.next() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if !c.is_control() || c == '\t' {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::strip_escapes;
    use crate::store::shell_quote;

    #[test]
    fn strips_colors_and_control_characters() {
        assert_eq!(strip_escapes("\u{1b}[32mok\u{1b}[0m done\u{7}"), "ok done");
    }

    #[test]
    fn quotes_only_when_needed() {
        assert_eq!(shell_quote("run_all.py"), "run_all.py");
        assert_eq!(shell_quote("two words"), "'two words'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}
