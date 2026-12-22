// runs: start commands in tmux and keep a record of every run.

mod control;
mod dash;
mod launch;
mod logfilter;
mod store;
mod usage;

const HELP: &str = "\
runs: start commands in tmux and keep a record of every run

Usage:
  runs -- <command> [args...]   Start a run in a window of the tmux session \"runs\"
  runs --name LABEL -- <command> ...
  runs, runs --dash             Dashboard of all runs
  runs --ls                     List runs
  runs --attach ID              Watch a running run (its tmux window)
  runs --log ID                 Its output in less (following it while it runs)
  runs --rerun ID               Run the same command again, in the same folder, with today's code
  runs --rerun ID --exact       ... with the run's exact code: a temporary git worktree at its
                                commit plus its uncommitted changes (removed with --rm/--clear)
  runs --kill ID [--force]      Stop it: TERM to everything it started (--force: KILL)
  runs --note ID TEXT           Add a note to a run (\"\" removes it; no text shows it)
  runs --rm ID                  Delete a finished run's record
  runs --clear [--yes]          Delete every finished run's record (asks first unless --yes)
  runs -V, --version            Show the version
  runs -h, --help               Show this help

Dashboard keys:
  up/down, j/k     Move
  enter, a         Attach to the run's tmux window
  l                Open its log
  n                Write a note on it (enter saves, esc cancels)
  x                Kill it (asks first: y = TERM, Y = KILL)
  d                Delete its record (finished runs only)
  f                Show or hide finished runs
  q, esc           Quit

Each run records its command, folder, git commit (plus uncommitted changes in diff.patch),
key environment variables, output, exit status, peak memory, CPU time and GPU memory in ~/.local/share/runs/<id>/
(set RUNS_DIR to change). The command gets your current environment (conda, modules, ...).";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(message) = dispatch(&args) {
        eprintln!("runs: {message}");
        std::process::exit(1);
    }
}

fn dispatch(args: &[String]) -> Result<(), String> {
    let id_arg = |index: usize| -> Result<u32, String> {
        let text = args.get(index).ok_or("needs a run id (see runs --ls)")?;
        text.parse().map_err(|_| format!("{text} is not a run id"))
    };

    match args.first().map(String::as_str) {
        None | Some("--dash") | Some("dash") => dash::run().map_err(|e| e.to_string()),
        Some("-V") | Some("--version") => {
            println!("runs {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("-h") | Some("--help") => {
            println!("{HELP}");
            Ok(())
        }
        Some("--") => launch::start_new(args[1..].to_vec(), None),
        Some("--rerun") | Some("rerun") => {
            let exact = args.iter().any(|a| a == "--exact");
            let id = args[1..].iter().find(|a| !a.starts_with('-')).ok_or("needs a run id")?;
            launch::rerun(id.parse().map_err(|_| format!("{id} is not a run id"))?, exact)
        }
        Some("--name") | Some("-n") => {
            let name = args.get(1).ok_or("--name needs a label")?.clone();
            if args.get(2).map(String::as_str) != Some("--") {
                return Err("usage: runs --name LABEL -- <command> [args...]".into());
            }
            launch::start_new(args[3..].to_vec(), Some(name))
        }
        Some("--ls") | Some("ls") => {
            control::print_list();
            Ok(())
        }
        Some("--kill") | Some("kill") => {
            let force = args.iter().any(|a| a == "--force" || a == "-9");
            let id = args[1..].iter().find(|a| !a.starts_with('-')).ok_or("needs a run id")?;
            let id = id.parse().map_err(|_| format!("{id} is not a run id"))?;
            println!("{}", control::kill(id, force)?);
            Ok(())
        }
        Some("--attach") | Some("attach") => run_in_terminal(control::attach_command(&store::load(id_arg(1)?)?)?),
        Some("--log") | Some("log") => run_in_terminal(control::log_command(&store::load(id_arg(1)?)?)?),
        Some("--rm") | Some("rm") => {
            println!("{}", control::remove(id_arg(1)?)?);
            Ok(())
        }
        Some("--note") | Some("note") => {
            let id = id_arg(1)?;
            if args.len() == 2 {
                let run = store::load(id)?;
                println!("{}", run.note.unwrap_or_else(|| format!("run {id} has no note")));
            } else {
                println!("{}", control::set_note(id, &args[2..].join(" "))?);
            }
            Ok(())
        }
        Some("--clear") | Some("clear") => {
            let yes = args.iter().any(|a| a == "--yes" || a == "-y");
            println!("{}", control::clear(yes)?);
            Ok(())
        }
        Some("__exec") => launch::exec(id_arg(1)?),
        Some("__log") => logfilter::run(args.get(1).ok_or("__log needs a file")?),
        Some(other) => Err(format!("unknown option {other}. To run a command, put -- before it: runs -- {other} ...")),
    }
}

/// Becomes less or tmux attach (exec), so Ctrl-C and the terminal are theirs alone.
fn run_in_terminal(mut command: std::process::Command) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    Err(command.exec().to_string())
}
