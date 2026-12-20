#!/usr/bin/env python3
"""A fake benchmark sweep for trying out `runs`.

    runs -- python3 examples/run_all.py              # ~1 minute, then "done"
    runs -- python3 examples/run_all.py --fail       # crashes halfway, shows as "failed (1)"
    runs -- python3 examples/run_all.py --long       # ~10 minutes, to try --attach and --kill

Each benchmark starts a worker process, so `runs --kill <id>` can be seen stopping children too
(check with `pgrep -f run_all_worker` before and after). Results go to results.csv in the
current folder.
"""

import argparse
import os
import subprocess
import sys
import time

BENCHMARKS = ["stencil-2d", "stencil-3d", "nas-cg", "spmv", "fft"]
NODE_COUNTS = [1, 2, 4, 8]

# Each worker just sleeps; its command line contains "run_all_worker" so it's easy to find with pgrep.
WORKER = "import sys, time; time.sleep(float(sys.argv[1]))  # run_all_worker"


def progress_bar(done, total, width=30):
    filled = int(width * done / total)
    return "[" + "#" * filled + "." * (width - filled) + f"] {done}/{total}"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--fail", action="store_true", help="crash halfway through")
    parser.add_argument("--long", action="store_true", help="take about 10 minutes instead of 1")
    args = parser.parse_args()

    seconds_per_step = 30.0 if args.long else 3.0
    steps = [(bench, nodes) for bench in BENCHMARKS for nodes in NODE_COUNTS]

    print(f"run_all.py: {len(steps)} runs, pid {os.getpid()}")
    print(f"  python: {sys.executable}")
    print(f"  conda env: {os.environ.get('CONDA_DEFAULT_ENV', '(none)')}")
    print(f"  OMP_NUM_THREADS: {os.environ.get('OMP_NUM_THREADS', '(not set)')}")
    print()

    with open("results.csv", "w") as results:
        results.write("benchmark,nodes,seconds\n")
        for index, (bench, nodes) in enumerate(steps, start=1):
            if args.fail and index > len(steps) // 2:
                print(f"\nerror: {bench} on {nodes} nodes ran out of memory", file=sys.stderr)
                sys.exit(1)

            worker = subprocess.Popen([sys.executable, "-c", WORKER, str(seconds_per_step / 4)])
            # Redraw one status line in place, like real progress bars do.
            for tick in range(4):
                print(f"\r  {progress_bar(index - 1, len(steps))}  {bench:<11} {nodes} node(s) {'.' * (tick + 1):<4}",
                      end="", flush=True)
                time.sleep(seconds_per_step / 4)
            worker.wait()

            fake_seconds = 100.0 / nodes * (1 + 0.1 * BENCHMARKS.index(bench))
            results.write(f"{bench},{nodes},{fake_seconds:.1f}\n")
            results.flush()
            print(f"\r  {progress_bar(index, len(steps))}  {bench:<11} {nodes} node(s): {fake_seconds:6.1f}s   ")

    print("\nall runs finished; results in results.csv")


if __name__ == "__main__":
    main()
