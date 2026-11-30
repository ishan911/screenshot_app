//! How much memory the app's games take: each worker's Chrome and all its processes
//! (renderers, GPU), plus the app. macOS counts them all under the app ("bsfg
//! Screens 17.7 GB" in Force Quit); what it counts is the physical footprint
//! (resident plus compressed and GPU memory), not RSS, which read 3.4 GB of those
//! 17.8 GB. See bsfg spec/browser-screens.md, "Memory limit".

use std::collections::HashMap;

/// Physical footprint of one process, bytes (macOS); resident size elsewhere.
pub fn footprint(pid: u32) -> u64 {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut std::ffi::c_void) -> i32;
        }
        // rusage_info_v2: 16-byte uuid, then u64s; ri_phys_footprint is the 8th u64
        // (byte 72). The buffer is larger than the struct.
        let mut buf = [0u64; 64];
        let ok = unsafe { proc_pid_rusage(pid as i32, 2, buf.as_mut_ptr() as *mut std::ffi::c_void) };
        if ok == 0 {
            return buf[9];
        }
        0
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let o = std::process::Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output();
        o.ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u64>().ok()).unwrap_or(0) * 1024
    }
    // not measured on Windows yet: the limit does not act there
    #[cfg(windows)]
    {
        let _ = pid;
        0
    }
}

/// pid -> parent pid, for every process.
fn parents() -> HashMap<u32, u32> {
    let mut out = HashMap::new();
    #[cfg(unix)]
    if let Ok(o) = std::process::Command::new("ps").args(["-axo", "pid=,ppid="]).output() {
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            let mut it = line.split_whitespace().filter_map(|x| x.parse::<u32>().ok());
            if let (Some(pid), Some(ppid)) = (it.next(), it.next()) {
                out.insert(pid, ppid);
            }
        }
    }
    out
}

/// A process and everything under it.
fn tree(root: u32, parents: &HashMap<u32, u32>) -> Vec<u32> {
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        let p = out[i];
        out.extend(parents.iter().filter(|(_, pp)| **pp == p).map(|(c, _)| *c));
        i += 1;
    }
    out
}

/// Footprint per worker slot, bytes: each Chrome (with all its processes) split evenly
/// over the slots using it (`Browsers::shares`). A Chrome no slot uses counts as slot
/// usize::MAX (still memory taken).
pub fn per_slot(chromes: &[(Vec<usize>, u32)]) -> Vec<(usize, u64)> {
    let parents = parents();
    let mut out = Vec::new();
    for (slots, pid) in chromes {
        let total: u64 = tree(*pid, &parents).into_iter().map(footprint).sum();
        if slots.is_empty() {
            out.push((usize::MAX, total));
        }
        for s in slots {
            out.push((*s, total / slots.len() as u64));
        }
    }
    out
}

/// Footprint of every process under the given Chromes, by Chrome's process kind
/// ("browser", "gpu-process", "renderer", "utility", ...), bytes, with a count of each.
/// For measuring what a shared Chrome saves (bench --per-chrome).
pub fn by_kind(roots: &[u32]) -> std::collections::BTreeMap<String, (u64, usize)> {
    let parents = parents();
    let mut kinds: HashMap<u32, String> = HashMap::new();
    #[cfg(unix)]
    if let Ok(o) = std::process::Command::new("ps").args(["-axww", "-o", "pid=,command="]).output() {
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            let line = line.trim_start();
            let (pid, cmd) = line.split_once(' ').unwrap_or((line, ""));
            if let Ok(pid) = pid.parse::<u32>() {
                let kind = cmd.split_whitespace().find_map(|a| a.strip_prefix("--type=")).unwrap_or("browser");
                kinds.insert(pid, kind.to_string());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    for root in roots {
        for pid in tree(*root, &parents) {
            let kind = kinds.get(&pid).cloned().unwrap_or_else(|| "other".into());
            let e = out.entry(kind).or_insert((0u64, 0usize));
            e.0 += footprint(pid);
            e.1 += 1;
        }
    }
    out
}

/// The machine's memory, bytes.
pub fn total_memory() -> u64 {
    sysinfo::System::new().map(|mut s| {
        s.refresh_memory();
        s.total_memory()
    })
    .unwrap_or(16 << 30)
}

/// The automatic limit for what the games take together: the machine's memory less
/// 5 GB for macOS and other apps, never under half of it (18 GB: 13 GB; was half, 9 GB,
/// which held this Mac at 1-2 games for days).
pub fn auto_limit(machine: u64) -> u64 {
    machine.saturating_sub(5 << 30).max(machine / 2)
}

pub fn gb(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

#[cfg(test)]
mod tests {
    #[test]
    fn auto_limit_leaves_5_gb_never_under_half() {
        let gb = |n: u64| n << 30;
        assert_eq!(super::auto_limit(gb(18)), gb(13));
        assert_eq!(super::auto_limit(gb(8)), gb(4));
        assert_eq!(super::auto_limit(gb(64)), gb(59));
    }

    #[test]
    fn reads_this_process() {
        let me = super::footprint(std::process::id());
        assert!(me > 1 << 20, "{me}");
        assert!(me < 8 << 30, "{me}");
    }
}

#[cfg(test)]
mod probe {
    /// SCREENS_PROBE_PIDS="1 2 3": prints our reading per pid (manual check)
    #[test]
    fn probe_pids() {
        for p in std::env::var("SCREENS_PROBE_PIDS").unwrap_or_default().split_whitespace() {
            let pid: u32 = p.parse().unwrap();
            println!("PROBE {pid} {} MB", super::footprint(pid) >> 20);
        }
        let chromes: Vec<(Vec<usize>, u32)> = std::env::var("SCREENS_PROBE_ROOTS").unwrap_or_default().split_whitespace().enumerate().map(|(i, p)| (vec![i], p.parse().unwrap())).collect();
        for (slot, b) in super::per_slot(&chromes) {
            println!("SLOT {slot} {} MB", b >> 20);
        }
    }
}
