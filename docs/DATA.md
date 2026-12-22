# What each run records

Each run gets your current environment (conda, modules, ...) and a real terminal, and its output
is also saved to a log. The dashboard shows each run's memory and CPU use, live while it runs and
the peak and total once it ends, plus GPU memory and utilization when `nvidia-smi` is available. Records live in `~/.local/share/runs/<id>/`, including uncommitted changes
(`diff.patch`) so you can tell exactly what code produced a result. Set `RUNS_DIR` to change the folder.
