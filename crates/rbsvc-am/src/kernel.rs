//! The real [`KernelOps`]: `kill(2)`, `/proc/<pid>/oom_score_adj` and the cgroup v2 freezer.

use crate::traits::KernelOps;

#[derive(Debug, Default)]
pub struct LinuxKernelOps {
    /// Root of the cgroup v2 hierarchy (`/sys/fs/cgroup`).
    pub cgroup_root: Option<String>,
}

impl LinuxKernelOps {
    pub fn new() -> Self {
        LinuxKernelOps { cgroup_root: Some("/sys/fs/cgroup".into()) }
    }
}

impl KernelOps for LinuxKernelOps {
    fn kill(&self, pid: i32, _uid: i32, _reason: &str) {
        if pid > 1 {
            // SAFETY: plain kill(2) of a pid.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
    fn set_oom_adj(&self, pid: i32, _uid: i32, adj: i32) {
        // lmkd's LMK_PROCPRIO writes the kernel score; until lmkd is ours, write it directly
        let adj = adj.clamp(-1000, 1000);
        let _ = std::fs::write(format!("/proc/{pid}/oom_score_adj"), adj.to_string());
    }
    fn set_sched_group(&self, _pid: i32, _uid: i32, _group: i32) {}
    fn freeze(&self, pid: i32, uid: i32, freeze: bool) -> Result<(), String> {
        let Some(root) = &self.cgroup_root else { return Err("no cgroup root".into()) };
        let path = format!("{root}/uid_{uid}/pid_{pid}/cgroup.freeze");
        std::fs::write(&path, if freeze { "1" } else { "0" }).map_err(|e| format!("{path}: {e}"))
    }
}
