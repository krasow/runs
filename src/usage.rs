// Memory and CPU use: live for running runs (summed over the run's process tree from /proc),
// and recorded when a run ends (from the kernel, through wait4).

use std::collections::{HashMap, HashSet};

/// What a running run's processes use right now.
#[derive(Default, Clone, Copy)]
pub struct Live {
    pub memory_kb: u64,
    /// User + system CPU time so far, in seconds (dividing a change in it by elapsed time gives cores).
    pub cpu_seconds: f64,
    pub processes: u32,
}

/// One process, from /proc/<pid>/stat.
pub struct Process {
    pub pid: i32,
    pub parent: i32,
    pub memory_kb: u64,
    /// User + system CPU time so far, in seconds.
    pub cpu_seconds: f64,
}

/// Every process on this machine.
pub fn processes() -> Vec<Process> {
    let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) / 1024) as u64;
    let Ok(entries) = std::fs::read_dir("/proc") else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|entry| {
            let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // Fields after the ")" that ends the process name: parent is 1, utime 11, stime 12, rss 21.
            let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
            let number = |index: usize| fields.get(index).and_then(|f| f.parse::<u64>().ok()).unwrap_or(0);
            Some(Process {
                pid,
                parent: fields.get(1)?.parse().ok()?,
                memory_kb: number(21) * page_kb,
                cpu_seconds: (number(11) + number(12)) as f64 / ticks_per_second,
            })
        })
        .collect()
}

/// `root` and everything it started, following parent links. This finds processes that moved to
/// their own process group or session, as MPI launchers do with their proxies and ranks; it can't
/// find ones that detached completely (daemons, whose parent becomes init).
pub fn tree(processes: &[Process], root: i32) -> HashSet<i32> {
    let mut members = HashSet::from([root]);
    // Parents can have higher pids than children (pid wraparound), so repeat until nothing is added.
    loop {
        let before = members.len();
        for process in processes {
            if members.contains(&process.parent) {
                members.insert(process.pid);
            }
        }
        if members.len() == before {
            return members.into_iter().filter(|pid| processes.iter().any(|p| p.pid == *pid)).collect();
        }
    }
}

/// What the processes in `members` use together.
pub fn total(processes: &[Process], members: &HashSet<i32>) -> Live {
    let mut live = Live::default();
    for process in processes.iter().filter(|p| members.contains(&p.pid)) {
        live.memory_kb += process.memory_kb;
        live.cpu_seconds += process.cpu_seconds;
        live.processes += 1;
    }
    live
}

/// "812 MB", "2.1 GB"
pub fn format_memory(kb: u64) -> String {
    let mb = kb as f64 / 1024.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

/// CPU use as a percentage of one core: "250%".
pub fn format_cpu(cpu_seconds: f64, wall_seconds: f64) -> String {
    if wall_seconds <= 0.0 {
        return "-".into();
    }
    format!("{:.0}%", 100.0 * cpu_seconds / wall_seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(format_memory(512 * 1024), "512 MB");
        assert_eq!(format_memory(2 * 1024 * 1024 + 100 * 1024), "2.1 GB");
        assert_eq!(format_cpu(30.0, 12.0), "250%");
    }

    #[test]
    fn finds_children_in_other_process_groups() {
        // A child that moves to its own session, like an MPI rank.
        let mut child = std::process::Command::new("setsid").args(["sleep", "5"]).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let table = processes();
        let members = tree(&table, std::process::id() as i32);
        let _ = child.kill();
        let _ = child.wait();
        assert!(members.contains(&(child.id() as i32)));
        assert!(total(&table, &members).memory_kb > 0);
    }
}

/// GPU use by one process group, from nvidia-smi.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Gpu {
    /// GPU memory its processes hold, summed.
    pub memory_mb: u64,
    /// Indices of the GPUs it's using.
    pub gpus: std::collections::BTreeSet<u32>,
    /// Average utilization of those GPUs, as a whole (other people's work on them counts too).
    pub utilization: Option<u32>,
}

/// GPU use summed by `owner_of(pid)` (e.g. which run a process belongs to; None skips it).
/// None if nvidia-smi isn't there or fails. `path` is the PATH to look for nvidia-smi in.
pub fn gpu_use(path: Option<&str>, owner_of: impl Fn(i32) -> Option<i32>) -> Option<HashMap<i32, Gpu>> {
    let query = |what: &str| -> Option<String> {
        let mut command = std::process::Command::new("nvidia-smi");
        command.args([what, "--format=csv,noheader,nounits"]);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let output = command.output().ok()?;
        output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let gpus = query("--query-gpu=index,uuid,utilization.gpu")?;
    let apps = query("--query-compute-apps=pid,gpu_uuid,used_memory")?;
    Some(group_gpu_use(&gpus, &apps, owner_of))
}

/// Combines nvidia-smi's two CSV answers ("index, uuid, utilization" per GPU and
/// "pid, gpu uuid, memory MiB" per process) into use per process group.
fn group_gpu_use(gpus: &str, apps: &str, group_of: impl Fn(i32) -> Option<i32>) -> HashMap<i32, Gpu> {
    let fields = |line: &str| line.split(',').map(|f| f.trim().to_string()).collect::<Vec<_>>();
    // uuid -> (index, utilization)
    let by_uuid: HashMap<String, (u32, Option<u32>)> = gpus
        .lines()
        .map(fields)
        .filter_map(|f| Some((f.get(1)?.clone(), (f.first()?.parse().ok()?, f.get(2).and_then(|u| u.parse().ok())))))
        .collect();
    let mut groups: HashMap<i32, Gpu> = HashMap::new();
    for app in apps.lines().map(fields) {
        let (Some(pid), Some(uuid)) = (app.first().and_then(|p| p.parse().ok()), app.get(1)) else { continue };
        let Some(group) = group_of(pid) else { continue };
        let gpu = groups.entry(group).or_default();
        // "[N/A]" when the driver won't say (e.g. some containers): count it as 0.
        gpu.memory_mb += app.get(2).and_then(|m| m.parse::<u64>().ok()).unwrap_or(0);
        if let Some((index, _)) = by_uuid.get(uuid) {
            gpu.gpus.insert(*index);
        }
    }
    for gpu in groups.values_mut() {
        let busy: Vec<u32> = by_uuid.values().filter(|(index, _)| gpu.gpus.contains(index)).filter_map(|(_, u)| *u).collect();
        if !busy.is_empty() {
            gpu.utilization = Some(busy.iter().sum::<u32>() / busy.len() as u32);
        }
    }
    groups
}

/// "GPU 0,1"
pub fn format_gpus(gpus: &std::collections::BTreeSet<u32>) -> String {
    let list: Vec<String> = gpus.iter().map(u32::to_string).collect();
    format!("GPU {}", list.join(","))
}

#[cfg(test)]
mod gpu_tests {
    use super::*;

    #[test]
    fn sums_gpu_use_per_process_group() {
        let gpus = "0, GPU-aaa, 90\n1, GPU-bbb, 70\n2, GPU-ccc, 0\n";
        let apps = "100, GPU-aaa, 2000\n101, GPU-bbb, 1000\n200, GPU-ccc, [N/A]\n";
        // 100 and 101 are one run (group 100); 200 is someone else's.
        let groups = group_gpu_use(gpus, apps, |pid| Some(if pid < 200 { 100 } else { 200 }));
        let run = &groups[&100];
        assert_eq!(run.memory_mb, 3000);
        assert_eq!(format_gpus(&run.gpus), "GPU 0,1");
        assert_eq!(run.utilization, Some(80));
        assert_eq!(groups[&200].memory_mb, 0);
    }
}
