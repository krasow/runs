// The record of every run, one folder each:
//
//   ~/.local/share/runs/<id>/run.json     command, folder, git commit, times, exit status
//   ~/.local/share/runs/<id>/output.log   everything the run printed
//   ~/.local/share/runs/<id>/diff.patch   uncommitted changes when it started (if any)
//
// Set RUNS_DIR to keep them somewhere else.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Run {
    pub id: u32,
    pub name: Option<String>,
    pub command: Vec<String>,
    pub cwd: String,
    pub host: String,
    pub started: DateTime<Local>,
    pub git: Option<GitInfo>,
    /// The environment variables that matter for reproducing the run (PATH, conda, CUDA, ...).
    pub env: BTreeMap<String, String>,
    /// The command's process; it leads the process group that --kill signals.
    pub pid: Option<u32>,
    /// Start time of `pid` from /proc, to tell it apart from a later process with the same pid.
    pub proc_start: Option<String>,
    pub ended: Option<DateTime<Local>>,
    pub exit_code: Option<i32>,
    /// Set when the run was ended by a signal (e.g. 15 for --kill, 9 for --kill --force).
    pub signal: Option<i32>,
    /// Peak memory of its largest process, and total CPU time (user + system) of everything it ran.
    #[serde(default)]
    pub peak_memory_kb: Option<u64>,
    #[serde(default)]
    pub cpu_seconds: Option<f64>,
    /// Peak GPU memory and the GPUs used, sampled every few seconds while it ran (if nvidia-smi exists).
    #[serde(default)]
    pub peak_gpu_memory_mb: Option<u64>,
    #[serde(default)]
    pub gpus: Option<Vec<u32>>,
    /// Your note on the run (`runs --note`, or `n` in the dashboard).
    #[serde(default)]
    pub note: Option<String>,
    /// Set for `runs --rerun`: the run this one repeats.
    #[serde(default)]
    pub rerun_of: Option<u32>,
    /// Set for `runs --rerun --exact`: the temporary git worktree holding the original code.
    #[serde(default)]
    pub worktree: Option<Worktree>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Worktree {
    /// The repository the worktree belongs to (needed to remove it).
    pub repo: String,
    pub path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct GitInfo {
    pub commit: String,
    pub branch: Option<String>,
    /// There were uncommitted changes; they are saved in diff.patch.
    pub dirty: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Starting,
    Running,
    Done,
    Failed(i32),
    Killed(i32),
    /// Marked running, but the process is gone (machine rebooted, tmux server killed, ...).
    Lost,
    /// Running on another machine sharing this folder; can't check from here.
    OtherHost,
}

impl Status {
    pub fn label(&self) -> String {
        match self {
            Status::Starting => "starting".into(),
            Status::Running => "running".into(),
            Status::Done => "done".into(),
            Status::Failed(code) => format!("failed ({code})"),
            Status::Killed(signal) => format!("killed ({})", signal_name(*signal)),
            Status::Lost => "lost".into(),
            Status::OtherHost => "on other host".into(),
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Status::Starting | Status::Running | Status::OtherHost)
    }
}

impl Run {
    pub fn status(&self) -> Status {
        if self.ended.is_some() {
            return match (self.signal, self.exit_code) {
                (Some(signal), _) => Status::Killed(signal),
                (None, Some(0)) => Status::Done,
                (None, code) => Status::Failed(code.unwrap_or(-1)),
            };
        }
        if self.host != hostname() {
            return Status::OtherHost;
        }
        match self.pid {
            Some(pid) if process_alive(pid, self.proc_start.as_deref()) => Status::Running,
            Some(_) => Status::Lost,
            None if (Local::now() - self.started).num_seconds() < 30 => Status::Starting,
            None => Status::Lost,
        }
    }

    /// "python3 run_all.py --size 4", on one line (line breaks inside arguments shown as ↵).
    pub fn command_line(&self) -> String {
        let line = self.command.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ");
        line.replace('\n', " ↵ ")
    }

    pub fn dir(&self) -> PathBuf {
        run_dir(self.id)
    }

    /// Deletes the run's record, and its worktree if it was an exact rerun.
    pub fn delete(&self) -> Result<(), String> {
        if let Some(worktree) = &self.worktree {
            let _ = std::process::Command::new("git")
                .args(["-C", &worktree.repo, "worktree", "remove", "--force", &worktree.path])
                .output();
            let _ = fs::remove_dir_all(&worktree.path);
        }
        fs::remove_dir_all(self.dir()).map_err(|e| format!("{}: {e}", self.dir().display()))
    }

    /// The command, or its label, plus "(rerun of 9)" for reruns.
    pub fn title(&self) -> String {
        let title = self.name.clone().unwrap_or_else(|| self.command_line());
        match self.rerun_of {
            Some(original) => format!("{title}  (rerun of {original})"),
            None => title,
        }
    }

    pub fn log_path(&self) -> PathBuf {
        self.dir().join("output.log")
    }

    /// tmux target of the run's window, e.g. "runs:run-9".
    pub fn tmux_target(&self) -> String {
        format!("{TMUX_SESSION}:{}", window_name(self.id))
    }

    pub fn save(&self) -> Result<(), String> {
        // Write to a temporary file and rename, so readers never see a half-written file.
        let path = self.dir().join("run.json");
        let temporary = self.dir().join("run.json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&temporary, json).map_err(|e| format!("{}: {e}", temporary.display()))?;
        fs::rename(&temporary, &path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

pub const TMUX_SESSION: &str = "runs";

pub fn window_name(id: u32) -> String {
    format!("run-{id}")
}

pub fn base_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("RUNS_DIR") {
        return PathBuf::from(dir);
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let data_home = std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| format!("{home}/.local/share"));
    Path::new(&data_home).join("runs")
}

pub fn run_dir(id: u32) -> PathBuf {
    base_dir().join(id.to_string())
}

/// Makes the folder for a new run and returns its id: one more than the highest so far.
/// Creating the folder claims the id, so two runs started at once can't get the same one.
pub fn claim_new_id() -> Result<u32, String> {
    fs::create_dir_all(base_dir()).map_err(|e| format!("{}: {e}", base_dir().display()))?;
    let mut id = all_ids().into_iter().max().unwrap_or(0) + 1;
    loop {
        match fs::create_dir(run_dir(id)) {
            Ok(()) => return Ok(id),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => id += 1,
            Err(error) => return Err(format!("{}: {error}", run_dir(id).display())),
        }
    }
}

fn all_ids() -> Vec<u32> {
    fs::read_dir(base_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect()
}

pub fn load(id: u32) -> Result<Run, String> {
    let path = run_dir(id).join("run.json");
    let text = fs::read_to_string(&path).map_err(|_| format!("no run {id}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Every run, newest first. Folders that can't be read are skipped.
/// Changes a run's record: loads the latest copy, applies `change` and saves it, so the wrapper
/// recording the exit and you adding a note don't overwrite each other's changes.
pub fn update(id: u32, change: impl FnOnce(&mut Run)) -> Result<Run, String> {
    let mut run = load(id)?;
    change(&mut run);
    run.save()?;
    Ok(run)
}

pub fn load_all() -> Vec<Run> {
    let mut runs: Vec<Run> = all_ids().into_iter().filter_map(|id| load(id).ok()).collect();
    runs.sort_by(|a, b| b.id.cmp(&a.id));
    runs
}

pub fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| fs::read_to_string("/etc/hostname"))
        .map(|name| name.trim().to_string())
        .unwrap_or_default()
}

/// Start time of a process (field 22 of /proc/<pid>/stat), to detect pid reuse.
pub fn process_start_time(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name (field 2) may contain spaces, so count from its closing ')'. Field 22 is index 19 after it.
    let after_name = stat.rsplit_once(')')?.1;
    after_name.split_whitespace().nth(19).map(String::from)
}

fn process_alive(pid: u32, expected_start: Option<&str>) -> bool {
    match (process_start_time(pid), expected_start) {
        (Some(start), Some(expected)) => start == expected,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

pub fn signal_name(signal: i32) -> String {
    match signal {
        1 => "HUP".into(),
        2 => "INT".into(),
        9 => "KILL".into(),
        15 => "TERM".into(),
        other => format!("signal {other}"),
    }
}

/// Quotes an argument for display or for `sh -c`, only when it needs it.
pub fn shell_quote(arg: &str) -> String {
    let plain = !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c));
    if plain {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}
