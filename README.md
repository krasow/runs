# runs

Start commands in tmux and keep a record of every run: command, folder, git commit, output and exit status.

> **Disclaimer:** made with AI as a personal tool.

```sh
cargo install --git https://github.com/krasow/runs
runs -- python3 run_all.py   # start a run in a window of the tmux session "runs"
runs                         # dashboard of all runs
runs --rerun 9 [--exact]     # run 9 again (--exact: with its exact code, in a temporary worktree)
runs --note 9 "baseline"     # remember which run was which
runs --kill 9                # stop run 9 and everything it started
runs --clear                 # delete all finished runs (asks first)
runs --help                  # everything else
```

To try it, [examples/run_all.py](examples/run_all.py) is a fake benchmark sweep: plain (about a minute),
`--fail` (crashes halfway) or `--long` (about 10 minutes, to try `--attach` and `--kill`).

Each run gets your current environment (conda, modules, ...) and a real terminal, and its output
is also saved to a log. The dashboard shows each run's memory and CPU use, live while it runs and
the peak and total once it ends, plus GPU memory and utilization when `nvidia-smi` is available. Records live in `~/.local/share/runs/<id>/`, including uncommitted changes
(`diff.patch`) so you can tell exactly what code produced a result. Set `RUNS_DIR` to change the folder.
