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
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::Local;

use crate::store::{self, GitInfo, Run, Worktree, TMUX_SESSION};

/// Environment variables kept in the run's record, for reproducing it. (The full environment
/// is passed to the run privately and not kept.)
fn worth_recording(name: &str) -> bool {
    const EXACT: [&str; 6] = ["PATH", "LD_LIBRARY_PATH", "VIRTUAL_ENV", "CUDA_VISIBLE_DEVICES", "LOADEDMODULES", "HOSTNAME"];
    const PREFIXES: [&str; 5] = ["CONDA_", "OMP_", "SLURM_", "JULIA_", "PYTHON"];
    EXACT.contains(&name) || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// What to start: a new command (`runs -- ...`) or a rerun of an earlier one.
pub struct Spec {
    pub command: Vec<String>,
    pub name: Option<String>,
    pub cwd: PathBuf,
    pub rerun_of: Option<u32>,
    pub worktree: Option<Worktree>,
}

/// `runs -- <command>`: start it in the current folder.
pub fn start_new(command: Vec<String>, name: Option<String>) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    start(Spec { command, name, cwd, rerun_of: None, worktree: None })
}

fn start(spec: Spec) -> Result<(), String> {
    let Spec { command, name, cwd, rerun_of, worktree } = spec;
    if command.is_empty() {
        return Err("nothing to run; usage: runs -- <command> [args...]".into());
    }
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
        peak_memory_kb: None,
        cpu_seconds: None,
        peak_gpu_memory_mb: None,
        gpus: None,
        note: None,
        rerun_of,
        worktree,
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

/// `runs --rerun ID`: the same command in the same folder, with the code as it is now.
/// `exact`: with the code as it was, from a temporary worktree at the run's commit plus its diff.patch.
pub fn rerun(id: u32, exact: bool) -> Result<(), String> {
    let original = store::load(id)?;
    let spec = |cwd: PathBuf, worktree: Option<Worktree>| Spec {
        command: original.command.clone(),
        name: original.name.clone(),
        cwd,
        rerun_of: Some(id),
        worktree,
    };
    if !exact {
        warn_if_code_changed(&original);
        return start(spec(PathBuf::from(&original.cwd), None));
    }

    let git = original.git.as_ref().ok_or(format!("run {id} wasn't in a git repository, so there's no exact code to restore"))?;
    let repo = git_output(Path::new(&original.cwd), &["rev-parse", "--show-toplevel"])
        .ok_or(format!("{} is no longer a git repository", original.cwd))?;
    let repo = repo.trim().to_string();
    let subfolder = Path::new(&original.cwd).strip_prefix(&repo).unwrap_or(Path::new("")).to_path_buf();

    let path = store::base_dir().join("worktrees").join(format!("rerun-of-{id}-{}", Local::now().format("%Y%m%d-%H%M%S")));
    let path_text = path.display().to_string();
    git_checked(Path::new(&repo), &["worktree", "add", "--detach", &path_text, &git.commit])?;
    let worktree = Worktree { repo: repo.clone(), path: path_text.clone() };

    let patch = original.dir().join("diff.patch");
    if patch.exists() {
        if let Err(error) = git_checked(&path, &["apply", "--binary", &patch.display().to_string()]) {
            let _ = Command::new("git").args(["-C", &repo, "worktree", "remove", "--force", &path_text]).output();
            return Err(format!("couldn't apply run {id}'s uncommitted changes: {error}"));
        }
    }
    println!("exact code of run {id} ({}{}) checked out in {path_text}", short(&git.commit), if patch.exists() { " + its uncommitted changes" } else { "" });
    if git.dirty && !patch.exists() {
        println!("note: run {id} had new untracked files, which weren't saved and aren't in the worktree");
    }
    start(spec(path.join(subfolder), Some(worktree)))
}

/// Tells you if the code in the run's folder differs from what the run used.
fn warn_if_code_changed(original: &Run) {
    let Some(was) = &original.git else { return };
    let folder = Path::new(&original.cwd);
    let Some(now) = git_output(folder, &["rev-parse", "HEAD"]) else { return };
    let now = now.trim();
    let dirty_now = git_output(folder, &["status", "--porcelain"]).is_some_and(|s| !s.trim().is_empty());
    if now != was.commit || dirty_now || was.dirty {
        let describe = |commit: &str, dirty: bool| format!("{}{}", short(commit), if dirty { "+dirty" } else { "" });
        println!(
            "note: code differs from run {}: it used {}, the folder now has {}. For the original code: runs --rerun {} --exact",
            original.id,
            describe(&was.commit, was.dirty),
            describe(now, dirty_now),
            original.id
        );
    }
}

fn git_output(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn git_checked(dir: &Path, args: &[&str]) -> Result<(), String> {
    let output = Command::new("git").arg("-C").arg(dir).args(args).output().map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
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
    let run = store::load(id)?;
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
            let (pid, proc_start) = (child.id(), store::process_start_time(child.id()));
            store::update(id, |run| {
                run.pid = Some(pid);
                run.proc_start = proc_start;
            })?;
            let gpu_sampler = GpuSampler::start(pid as i32, environment.get("PATH").cloned());
            let result = wait_with_usage(pid)?;
            (result.0, result.1, gpu_sampler.finish())
        }
        Err(error) => {
            eprintln!("runs: couldn't start {}: {error}", run.command[0]);
            store::update(id, |run| {
                run.ended = Some(Local::now());
                run.exit_code = Some(127);
            })?;
            pause_before_closing();
            return Ok(());
        }
    };

    let (status, usage, gpu) = status;
    let run = store::update(id, |run| {
        run.ended = Some(Local::now());
        run.exit_code = status.code();
        run.signal = status.signal();
        run.peak_memory_kb = Some(usage.ru_maxrss.max(0) as u64);
        let seconds = |time: libc::timeval| time.tv_sec as f64 + time.tv_usec as f64 / 1e6;
        run.cpu_seconds = Some(seconds(usage.ru_utime) + seconds(usage.ru_stime));
        if let Some(gpu) = gpu {
            run.peak_gpu_memory_mb = Some(gpu.memory_mb);
            run.gpus = Some(gpu.gpus.into_iter().collect());
        }
    })?;
    println!("── run {id} {}", run.status().label());
    if !status.success() {
        pause_before_closing();
    }
    Ok(())
}

/// Samples the run's GPU use every 2 seconds in the background, keeping the peak memory and every
/// GPU it touched. Does nothing without nvidia-smi.
struct GpuSampler {
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
    seen: std::sync::Arc<std::sync::Mutex<Option<crate::usage::Gpu>>>,
}

impl GpuSampler {
    fn start(command_pid: i32, path: Option<String>) -> GpuSampler {
        let sampler = GpuSampler { done: Default::default(), seen: Default::default() };
        let (done, seen) = (sampler.done.clone(), sampler.seen.clone());
        std::thread::spawn(move || {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                // Stop quietly on machines without nvidia-smi.
                let members = crate::usage::tree(&crate::usage::processes(), command_pid);
                let in_run = |pid| members.contains(&pid).then_some(0);
                let Some(found) = crate::usage::gpu_use(path.as_deref(), in_run) else { return };
                if let Some(now) = found.get(&0) {
                    let mut seen = seen.lock().unwrap();
                    let peak = seen.get_or_insert_with(Default::default);
                    peak.memory_mb = peak.memory_mb.max(now.memory_mb);
                    peak.gpus.extend(&now.gpus);
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });
        sampler
    }

    /// What it saw: None if the run never used a GPU (or there's no nvidia-smi).
    fn finish(self) -> Option<crate::usage::Gpu> {
        self.done.store(true, std::sync::atomic::Ordering::Relaxed);
        self.seen.lock().unwrap().take()
    }
}

/// Waits for the command and returns its exit status plus the kernel's resource totals for it and
/// every descendant it waited for: CPU time, and the peak memory of the largest one.
fn wait_with_usage(pid: u32) -> Result<(std::process::ExitStatus, libc::rusage), String> {
    let mut raw_status = 0;
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    loop {
        let result = unsafe { libc::wait4(pid as i32, &mut raw_status, 0, &mut usage) };
        if result == pid as i32 {
            return Ok((std::process::ExitStatus::from_raw(raw_status), usage));
        }
        let error = std::io::Error::last_os_error();
        // Ctrl-C or --kill reaching this wrapper interrupts the wait; keep waiting for the command.
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error.to_string());
        }
    }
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
