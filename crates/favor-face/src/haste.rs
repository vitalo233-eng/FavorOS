//! Somebody waits before a dark screen: for the second a look takes it runs on the strong cores,
//! and they do not begin slowly.

use std::path::Path;

/// The strong cores, when a chip has weak ones as well.
fn strong(all: &[(usize, u32)]) -> Vec<usize> {
    let most = all.iter().map(|c| c.1).max().unwrap_or(0);
    let v: Vec<usize> = all.iter().filter(|c| c.1 * 2 >= most).map(|c| c.0).collect();
    // One or two are fewer than all of them together.
    if v.len() < all.len() && v.len() >= 3 { v } else { Vec::new() }
}

fn cores(root: &Path) -> Vec<(usize, u32)> {
    let one = |e: std::fs::DirEntry| {
        let n = e.file_name().to_str()?.strip_prefix("cpu")?.parse().ok()?;
        Some((n, std::fs::read_to_string(e.path().join("cpu_capacity")).ok()?.trim().parse().ok()?))
    };
    std::fs::read_dir(root).into_iter().flatten().flatten().filter_map(one).collect()
}

/// As the kernel has it (`struct sched_attr`).
#[repr(C)]
struct Attr {
    size: u32,
    policy: u32,
    flags: u64,
    nice: i32,
    priority: u32,
    times: [u64; 3],
    least: u32,
    most: u32,
}

/// For this thread and all that it starts later. Whatever the system does not know stays as it was.
pub fn hurry() {
    let v = strong(&cores(Path::new("/sys/devices/system/cpu")));
    // SAFETY: plain calls about this thread; both structures live as long as the calls.
    unsafe {
        if !v.is_empty() {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            v.iter().filter(|c| **c < libc::CPU_SETSIZE as usize).for_each(|c| libc::CPU_SET(*c, &mut set));
            libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set);
        }
        // SCHED_FLAG_KEEP_ALL and SCHED_FLAG_UTIL_CLAMP_MIN: only the least speed changes.
        let a = Attr { size: size_of::<Attr>() as u32, policy: 0, flags: 0x08 | 0x10 | 0x20, nice: 0, priority: 0, times: [0; 3], least: 900, most: 0 };
        libc::syscall(libc::SYS_sched_setattr, 0, &a, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_chip_with_weak_cores_is_split() {
        let phone: Vec<(usize, u32)> = [276, 276, 276, 276, 849, 849, 849, 1024].into_iter().enumerate().collect();
        assert_eq!(strong(&phone), [4, 5, 6, 7]);
        assert!(strong(&[(0, 1024), (1, 1024)]).is_empty() && strong(&[]).is_empty());
        assert!(strong(&[(0, 300), (1, 300), (2, 1024)]).is_empty(), "one alone is not enough");
    }
}
