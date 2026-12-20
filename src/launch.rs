// Starting a run.
//
// `runs -- cmd args` records the run, then opens a window in the detached tmux session "runs" that
// runs `runs __exec <id>`. That wrapper, inside the window:
//   1. copies everything the window shows into output.log (tmux pipe-pane, cleaned by `runs __log`),
//   2. runs the command with your environment and a real terminal (progress bars, Ctrl-C work),
//   3. records the exit code or signal when it ends; then the window closes.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Command;

use chrono::Local;

use crate::store::{self, GitInfo, Run, TMUX_SESSION};

/// Environment variables kept in the run's record, for reproducing it. (The full environment
/// is passed to the run privately and not kept.)
fn worth_recording(name: &str) -> bool {
    const EXACT: [&str; 6] = ["PATH", "LD_LIBRARY_PATH", "VIRTUAL_ENV", "CUDA_VISIBLE_DEVICES", "LOADEDMODULES", "HOSTNAME"];
    const PREFIXES: [&str; 5] = ["CONDA_", "OMP_", "SLURM_", "JULIA_", "PYTHON"];
    EXACT.contains(&name) || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

pub fn start(command: Vec<String>, name: Option<String>) -> Result<(), String> {
    if command.is_empty() {
        return Err("nothing to run; usage: runs -- <command> [args...]".into());
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let cwd_text = cwd.display().to_string();
    let environment: BTreeMap<String, String> = std::env::vars().collect();

    let id = store::claim_new_id()?;
    let git = git_info(&cwd, &store::run_dir(id).join("diff.patch"));
    let run = Run {
        id,
        name,
        command,
        cwd: cwd_text.clone(),
        host: store::hostname(),
        started: Local::now(),
        git,
        env: environment.iter().filter(|(k, _)| worth_recording(k)).map(|(k, v)| (k.clone(), v.clone())).collect(),
        pid: None,
        proc_start: None,
        ended: None,
        exit_code: None,
        signal: None,
    };
    run.save()?;

    // The full environment goes to the wrapper through a file only you can read; it deletes it on start.
    let env_file = run.dir().join("env.json");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&env_file)
        .map_err(|e| format!("{}: {e}", env_file.display()))?;
    file.write_all(serde_json::to_string(&environment).unwrap().as_bytes()).map_err(|e| e.to_string())?;

    open_tmux_window(&run, &cwd_text)?;

    let commit = run.git.as_ref().map(|g| format!(" at {}{}", short(&g.commit), if g.dirty { "+dirty" } else { "" }));
    println!("run {id} started{}: {}", commit.unwrap_or_default(), run.command_line());
    println!("  watch: runs --attach {id}   log: runs --log {id}   kill: runs --kill {id}   all: runs --dash");
    Ok(())
}

fn open_tmux_window(run: &Run, cwd: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.display().to_string();
    let id = run.id.to_string();
    let window = store::window_name(run.id);
    let session_exists = Command::new("tmux")
        .args(["has-session", "-t", &format!("={TMUX_SESSION}")])
        .output()
        .map(|o| o.status.success())
        .map_err(|e| format!("couldn't run tmux ({e}); runs needs tmux"))?;

    // With several arguments after the options, tmux runs them directly (no shell, no quoting issues).
    let mut tmux = Command::new("tmux");
    if session_exists {
        tmux.args(["new-window", "-d", "-t", &format!("={TMUX_SESSION}:"), "-n", &window]);
    } else {
        tmux.args(["new-session", "-d", "-s", TMUX_SESSION, "-n", &window]);
    }
    tmux.args(["-c", cwd, &exe, "__exec", &id]);
    let output = tmux.output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!("tmux failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(())
}

/// Commit, branch and whether there are uncommitted changes (saved to `diff_path`).
fn git_info(cwd: &Path, diff_path: &Path) -> Option<GitInfo> {
    let git = |args: &[&str]| -> Option<String> {
        let output = Command::new("git").arg("-C").arg(cwd).args(args).output().ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let commit = git(&["rev-parse", "HEAD"])?.trim().to_string();
    let branch = git(&["branch", "--show-current"]).map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
    let diff = git(&["diff", "HEAD", "--binary"]).unwrap_or_default();
    let untracked = git(&["ls-files", "--others", "--exclude-standard"]).unwrap_or_default();
    let dirty = !diff.is_empty() || !untracked.trim().is_empty();
    if !diff.is_empty() {
        let _ = fs::write(diff_path, diff);
    }
    Some(GitInfo { commit, branch, dirty })
}

/// The wrapper inside the tmux window (`runs __exec <id>`); see the top of this file.
pub fn exec(id: u32) -> Result<(), String> {
    let mut run = store::load(id)?;
    let env_file = run.dir().join("env.json");
    let environment: BTreeMap<String, String> = fs::read_to_string(&env_file)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let _ = fs::remove_file(&env_file);

    // Copy the window's output into the log, cleaned into plain lines (see logfilter.rs).
    if let (Ok(pane), Ok(exe)) = (std::env::var("TMUX_PANE"), std::env::current_exe()) {
        let exe = store::shell_quote(&exe.display().to_string());
        let log = store::shell_quote(&run.log_path().display().to_string());
        let _ = Command::new("tmux").args(["pipe-pane", "-o", "-t", &pane, &format!("{exe} __log {log}")]).status();
    }
    println!("── run {id}: {}  ({})", run.command_line(), run.cwd);

    // The command runs in this process group, which --kill signals as a whole. This wrapper must
    // outlive it to record the result, so it catches INT/TERM/HUP with a handler that does nothing.
    // (A handler, unlike ignoring, is reset for the command when it starts, so Ctrl-C still stops it.)
    survive_signals();

    let mut child = Command::new(&run.command[0])
        .args(&run.command[1..])
        .current_dir(&run.cwd)
        .env_clear()
        .envs(&environment)
        .spawn();
    let status = match &mut child {
        Ok(child) => {
            run.pid = Some(child.id());
            run.proc_start = store::process_start_time(child.id());
            run.save()?;
            child.wait().map_err(|e| e.to_string())?
        }
        Err(error) => {
            eprintln!("runs: couldn't start {}: {error}", run.command[0]);
            run.ended = Some(Local::now());
            run.exit_code = Some(127);
            run.save()?;
            pause_before_closing();
            return Ok(());
        }
    };

    run.ended = Some(Local::now());
    run.exit_code = status.code();
    run.signal = status.signal();
    run.save()?;
    println!("── run {id} {}", run.status().label());
    if !status.success() {
        pause_before_closing();
    }
    Ok(())
}

extern "C" fn do_nothing(_signal: libc::c_int) {}

fn survive_signals() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: installing a handler that does nothing is async-signal-safe.
        unsafe {
            libc::signal(signal, do_nothing as *const () as libc::sighandler_t);
        }
    }
}

/// Keeps a failed run's window open briefly so you can read the error if you're attached.
fn pause_before_closing() {
    std::thread::sleep(std::time::Duration::from_secs(5));
}

pub fn short(commit: &str) -> &str {
    &commit[..commit.len().min(8)]
}
