//! Memory of the whole account.
//!
//! systemd keeps everything a user runs in one cgroup, `user-<uid>.slice`.
//! Without it the memory of the machine is reported.

use std::fs;
use std::path::Path;

const CGROUPS: &str = "/sys/fs/cgroup";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    pub used_bytes: u64,
    /// What the account may use at most.
    pub total_bytes: Option<u64>,
}

/// `None` when the system does not tell, as on macOS.
pub fn memory() -> Option<Memory> {
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    let cgroup = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let machine = parse_meminfo(&fs::read_to_string("/proc/meminfo").unwrap_or_default());
    let Some(account) = in_slice(Path::new(CGROUPS), &cgroup, uid) else {
        return machine;
    };
    let totals = [account.total_bytes, machine.and_then(|m| m.total_bytes)];
    Some(Memory {
        total_bytes: totals.into_iter().flatten().min(),
        ..account
    })
}

fn in_slice(root: &Path, cgroup: &str, uid: u32) -> Option<Memory> {
    let dir = root.join(user_slice(cgroup, uid)?);
    let read = |dir: &Path, file: &str| fs::read_to_string(dir.join(file)).ok();
    let current = parse_bytes(&read(&dir, "memory.current")?)?;
    // Cached files that the kernel drops as soon as memory is needed.
    let cache = read(&dir, "memory.stat")
        .and_then(|stat| field(&stat, "inactive_file "))
        .unwrap_or(0);
    // The limits of the cgroups above apply as well.
    let total_bytes = dir
        .ancestors()
        .take_while(|dir| dir.starts_with(root))
        .flat_map(|dir| ["memory.high", "memory.max"].map(|file| read(dir, file)))
        .flatten()
        .filter_map(|limit| parse_bytes(&limit))
        .min();
    Some(Memory {
        used_bytes: current.saturating_sub(cache),
        total_bytes,
    })
}

/// The cgroup of the user in `/proc/self/cgroup` (cgroup v2), without the
/// leading slash.
fn user_slice(cgroup: &str, uid: u32) -> Option<&Path> {
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::/"))?;
    let slice = format!("user-{uid}.slice");
    Path::new(path)
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == slice.as_str()))
}

fn parse_meminfo(text: &str) -> Option<Memory> {
    let total = field(text, "MemTotal:")? * 1024;
    let available = field(text, "MemAvailable:")? * 1024;
    Some(Memory {
        used_bytes: total.saturating_sub(available),
        total_bytes: Some(total),
    })
}

/// `None` for `max`, which means no limit.
fn parse_bytes(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

/// The number that follows `name` at the start of a line.
fn field(text: &str, name: &str) -> Option<u64> {
    let rest = text.lines().find_map(|line| line.strip_prefix(name))?;
    rest.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CGROUP: &str = "0::/user.slice/user-1000.slice/user@1000.service/tmux-spawn-a.scope\n";

    #[test]
    fn finds_the_slice_of_the_user() {
        let slice = Path::new("user.slice/user-1000.slice");
        assert_eq!(user_slice(CGROUP, 1000), Some(slice));
        assert_eq!(user_slice(CGROUP, 100), None);
        assert_eq!(user_slice("0::/\n", 1000), None);
        assert_eq!(user_slice("4:memory:/user.slice\n", 1000), None);
    }

    #[test]
    fn the_smallest_limit_above_the_account_counts() {
        let root = tempfile::tempdir().unwrap();
        let slice = root.path().join("user.slice/user-1000.slice");
        fs::create_dir_all(&slice).unwrap();
        let read = || in_slice(root.path(), CGROUP, 1000);
        assert_eq!(read(), None);

        fs::write(slice.join("memory.current"), "900\n").unwrap();
        let memory = |used_bytes, total_bytes| {
            Some(Memory {
                used_bytes,
                total_bytes,
            })
        };
        assert_eq!(read(), memory(900, None));

        let stat = "anon 1\nfile 500\ninactive_file 300\nactive_file 200\n";
        fs::write(slice.join("memory.stat"), stat).unwrap();
        fs::write(slice.join("memory.high"), "max\n").unwrap();
        fs::write(slice.join("memory.max"), "5000\n").unwrap();
        assert_eq!(read(), memory(600, Some(5000)));

        fs::write(root.path().join("memory.max"), "4000\n").unwrap();
        assert_eq!(read(), memory(600, Some(4000)));
    }

    #[test]
    fn the_machine_counts_available_memory_as_free() {
        let text = "MemTotal:       1000 kB\nMemFree:  100 kB\nMemAvailable:    400 kB\n";
        assert_eq!(
            parse_meminfo(text),
            Some(Memory {
                used_bytes: 600 * 1024,
                total_bytes: Some(1000 * 1024),
            })
        );
        assert_eq!(parse_meminfo(""), None);
    }
}
