# runs

Start commands in tmux and keep a record of every run: command, folder, git commit, output and exit status.

> **Disclaimer:** made with AI as a personal tool.

```sh
cargo install --git https://github.com/krasow/runs
runs -- python3 run_all.py   # start a run in a window of the tmux session "runs"
runs                         # dashboard of all runs
runs --kill 9                # stop run 9 and everything it started
runs --help                  # everything else
```

Each run gets your current environment (conda, modules, ...) and a real terminal, and its output
is also saved to a log. Records live in `~/.local/share/runs/<id>/`, including uncommitted changes
(`diff.patch`) so you can tell exactly what code produced a result. Set `RUNS_DIR` to change the folder.
