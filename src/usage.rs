// Memory and CPU use: live for running runs (summed over the run's process group from /proc),
// and recorded when a run ends (from the kernel, through wait4).

use std::collections::HashMap;

/// What a running run's processes use right now.
#[derive(Default, Clone, Copy)]
pub struct Live {
    pub memory_kb: u64,
    /// User + system CPU time so far, in seconds (dividing a change in it by elapsed time gives cores).
    pub cpu_seconds: f64,
    pub processes: u32,
}

/// Usage of every process group, keyed by group id, in one pass over /proc.
pub fn by_process_group() -> HashMap<i32, Live> {
    let ticks_per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) / 1024) as u64;
    let mut groups: HashMap<i32, Live> = HashMap::new();
    let Ok(entries) = std::fs::read_dir("/proc") else { return groups };
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
        // Fields after the ")" that ends the process name: state is 0, pgrp 2, utime 11, stime 12, rss 21.
        let Some((_, rest)) = stat.rsplit_once(')') else { continue };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let number = |index: usize| fields.get(index).and_then(|f| f.parse::<u64>().ok()).unwrap_or(0);
        let Some(group) = fields.get(2).and_then(|f| f.parse::<i32>().ok()) else { continue };
        let live = groups.entry(group).or_default();
        live.memory_kb += number(21) * page_kb;
        live.cpu_seconds += (number(11) + number(12)) as f64 / ticks_per_second;
        live.processes += 1;
    }
    groups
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
    fn sees_this_process_group() {
        let group = unsafe { libc::getpgrp() };
        let live = by_process_group().get(&group).copied().unwrap_or_default();
        assert!(live.processes >= 1 && live.memory_kb > 0);
    }
}
