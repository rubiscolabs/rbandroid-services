//! The bounded process start queue (docs/SYSTEM.md F53).
//!
//! `ProcessManager` emits one `StartProcess` per process it wants; forking them all at once (a `BOOT_COMPLETED` that reaches 30
//! receiver apps) starves a small machine: every fresh app process dex-loads, nothing attaches inside `proc_start_timeout`, the AM
//! kills and restarts them, and the zygote handshake of other clients times out. The real AMS never forks a flood either: the
//! modern broadcast queue cold-starts one receiver process at a time and runs at most `MAX_RUNNING_PROCESS_QUEUES` (4) queues.
//!
//! This queue sits between the effect and the zygote: at most `max` processes are *starting* (forked or being forked, not yet attached
//! to the AM = `bindApplication` sent, or dead, or failed); the rest wait FIFO, user-visible starts (activity, service, provider,
//! instrumentation, restarts) before broadcast-receiver starts, and broadcast starts never take the last slot. Nothing here blocks:
//! the owner pushes fork actions to the zygote lane when `take_ready` returns requests, and `release` is called from the effects
//! that end the starting phase. Timeouts: a request that waits longer than `queue_timeout_ms` fails like a failed fork
//! (`process_start_failed`), a slot held longer than `slot_timeout_ms` without attaching is given back (the AM's own
//! `proc_start_timeout` kills such a process; the slot timeout only guards against a lost release).

use std::collections::{HashMap, VecDeque};

use rbproc::{HostingType, ProcId, ProcessStartRequest};

#[derive(Debug, Clone)]
pub struct StartQueueConfig {
    /// Concurrent starting processes (`RB_AM_START_CONCURRENCY`, default 3; 0 = unbounded).
    pub max: usize,
    /// Of those, at most this many for broadcast receivers (so a boot flood never blocks an activity start). Default `max - 1` (>= 1).
    pub lazy_max: usize,
    pub queue_timeout_ms: u64,
    pub slot_timeout_ms: u64,
}

impl Default for StartQueueConfig {
    fn default() -> Self {
        let max = std::env::var("RB_AM_START_CONCURRENCY").ok().and_then(|v| v.parse().ok()).unwrap_or(3usize);
        StartQueueConfig { max, lazy_max: max.saturating_sub(1).max(1), queue_timeout_ms: 120_000, slot_timeout_ms: 30_000 }
    }
}

struct Queued {
    req: ProcessStartRequest,
    at: u64,
}

struct Slot {
    seq: u64,
    lazy: bool,
    since: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartStats {
    pub queued: u64,
    pub forked: u64,
    pub max_waiting: usize,
    pub max_starting: usize,
    pub queue_timeouts: u64,
    pub slot_timeouts: u64,
}

pub struct StartQueue {
    cfg: StartQueueConfig,
    urgent: VecDeque<Queued>,
    lazy: VecDeque<Queued>,
    starting: HashMap<ProcId, Slot>,
    pub stats: StartStats,
}

/// What `take_ready` decided.
#[derive(Default)]
pub struct Ready {
    /// Fork these now (they hold a slot).
    pub fork: Vec<ProcessStartRequest>,
    /// Waited too long: fail them (`process_start_failed(seq, reason)`).
    pub expired: Vec<(u64, String)>,
}

fn is_lazy(r: &ProcessStartRequest) -> bool {
    matches!(r.hosting.kind, HostingType::BroadcastReceiver)
}

impl StartQueue {
    pub fn new(cfg: StartQueueConfig) -> Self {
        StartQueue { cfg, urgent: VecDeque::new(), lazy: VecDeque::new(), starting: HashMap::new(), stats: StartStats::default() }
    }

    pub fn push(&mut self, req: ProcessStartRequest, now: u64) {
        self.stats.queued += 1;
        let q = Queued { req, at: now };
        if is_lazy(&q.req) {
            self.lazy.push_back(q);
        } else {
            self.urgent.push_back(q);
        }
        self.stats.max_waiting = self.stats.max_waiting.max(self.waiting());
    }

    pub fn waiting(&self) -> usize {
        self.urgent.len() + self.lazy.len()
    }
    pub fn starting(&self) -> usize {
        self.starting.len()
    }

    /// The start of `proc` is over (attached, failed, died). Returns whether it held a slot.
    pub fn release(&mut self, proc: ProcId) -> bool {
        self.starting.remove(&proc).is_some()
    }

    /// Expires what waited or held a slot too long, then hands out free slots (urgent before lazy).
    pub fn take_ready(&mut self, now: u64) -> Ready {
        let mut out = Ready::default();
        for q in [&mut self.urgent, &mut self.lazy] {
            while q.front().is_some_and(|x| now.saturating_sub(x.at) >= self.cfg.queue_timeout_ms) {
                let x = q.pop_front().unwrap();
                self.stats.queue_timeouts += 1;
                out.expired.push((x.req.start_seq, format!("start queue timeout after {} ms", now - x.at)));
            }
        }
        let timeout = self.cfg.slot_timeout_ms;
        let before = self.starting.len();
        self.starting.retain(|_, s| now.saturating_sub(s.since) < timeout);
        self.stats.slot_timeouts += (before - self.starting.len()) as u64;
        let unbounded = self.cfg.max == 0;
        loop {
            if !unbounded && self.starting.len() >= self.cfg.max {
                break;
            }
            let lazy_running = self.starting.values().filter(|s| s.lazy).count();
            let next = if let Some(q) = self.urgent.pop_front() {
                q
            } else if (unbounded || lazy_running < self.cfg.lazy_max) && !self.lazy.is_empty() {
                self.lazy.pop_front().unwrap()
            } else {
                break;
            };
            self.starting.insert(next.req.proc, Slot { seq: next.req.start_seq, lazy: is_lazy(&next.req), since: now });
            self.stats.forked += 1;
            self.stats.max_starting = self.stats.max_starting.max(self.starting.len());
            out.fork.push(next.req);
        }
        out
    }

    /// When `take_ready` has something to expire.
    pub fn next_deadline(&self) -> Option<u64> {
        let q = [self.urgent.front(), self.lazy.front()].into_iter().flatten().map(|x| x.at + self.cfg.queue_timeout_ms);
        let s = self.starting.values().map(|s| s.since + self.cfg.slot_timeout_ms);
        q.chain(s).min()
    }

    /// `start_seq` of a request still waiting (tests, diagnostics).
    pub fn is_waiting(&self, seq: u64) -> bool {
        self.urgent.iter().chain(self.lazy.iter()).any(|q| q.req.start_seq == seq)
    }
    pub fn slot_seq(&self, proc: ProcId) -> Option<u64> {
        self.starting.get(&proc).map(|s| s.seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbproc::{HostingRecord, ZygoteKind};

    fn req(n: u64, kind: HostingType) -> ProcessStartRequest {
        ProcessStartRequest {
            proc: ProcId(n as u32),
            start_seq: n,
            entry_point: "android.app.ActivityThread".into(),
            process_name: format!("p{n}"),
            uid: 10000 + n as i32,
            gid: 10000 + n as i32,
            gids: vec![],
            runtime_flags: 0,
            mount_external: 0,
            target_sdk_version: 36,
            se_info: String::new(),
            abi: "arm64-v8a".into(),
            instruction_set: None,
            app_data_dir: String::new(),
            invoke_with: None,
            package_name: format!("pkg{n}"),
            owner_uid: 10000,
            zygote_policy_flags: 0,
            is_top_app: false,
            disabled_compat_changes: vec![],
            data_isolation_packages: vec![],
            zygote_args: vec![],
            zygote: ZygoteKind::Regular,
            isolated: false,
            hosting: HostingRecord::new(kind, "x"),
            start_uptime: 0,
        }
    }
    fn cfg(max: usize) -> StartQueueConfig {
        StartQueueConfig { max, lazy_max: max.saturating_sub(1).max(1), queue_timeout_ms: 1000, slot_timeout_ms: 500 }
    }
    fn seqs(r: &Ready) -> Vec<u64> {
        r.fork.iter().map(|x| x.start_seq).collect()
    }

    #[test]
    fn at_most_max_start_and_the_rest_wait_fifo() {
        let mut q = StartQueue::new(cfg(2));
        for n in 1..=5 {
            q.push(req(n, HostingType::Service), 0);
        }
        assert_eq!(seqs(&q.take_ready(0)), vec![1, 2]);
        assert_eq!(q.waiting(), 3);
        assert!(q.take_ready(1).fork.is_empty());
        assert!(q.release(ProcId(1)));
        assert!(!q.release(ProcId(1)), "second release is a no-op");
        assert_eq!(seqs(&q.take_ready(2)), vec![3]);
        q.release(ProcId(2));
        q.release(ProcId(3));
        assert_eq!(seqs(&q.take_ready(3)), vec![4, 5]);
        assert_eq!(q.stats.max_starting, 2);
        assert_eq!(q.stats.forked, 5);
    }

    #[test]
    fn broadcast_starts_wait_behind_user_visible_ones_and_never_take_the_last_slot() {
        let mut q = StartQueue::new(cfg(3));
        for n in 1..=6 {
            q.push(req(n, HostingType::BroadcastReceiver), 0);
        }
        assert_eq!(seqs(&q.take_ready(0)), vec![1, 2], "lazy_max = 2 of 3");
        q.push(req(10, HostingType::Activity), 1);
        assert_eq!(seqs(&q.take_ready(1)), vec![10], "the free slot is for the activity");
        q.release(ProcId(1));
        q.push(req(11, HostingType::Activity), 2);
        q.release(ProcId(2));
        // urgent first, then the next broadcast
        assert_eq!(seqs(&q.take_ready(3)), vec![11, 3]);
    }

    #[test]
    fn requests_that_wait_too_long_fail_and_lost_slots_come_back() {
        let mut q = StartQueue::new(cfg(1));
        q.push(req(1, HostingType::Service), 0);
        q.push(req(2, HostingType::Service), 0);
        assert_eq!(seqs(&q.take_ready(0)), vec![1]);
        assert_eq!(q.next_deadline(), Some(500));
        // slot 1 is lost at 500: given back, request 2 starts
        assert_eq!(seqs(&q.take_ready(500)), vec![2]);
        assert_eq!(q.stats.slot_timeouts, 1);
        let mut q = StartQueue::new(cfg(1));
        q.push(req(1, HostingType::Service), 0);
        q.push(req(2, HostingType::Service), 100);
        q.take_ready(0);
        q.starting.get_mut(&ProcId(1)).unwrap().since = 10_000; // a slot that stays busy
        let r = q.take_ready(1100);
        assert_eq!(r.expired.len(), 1);
        assert!(r.expired[0].1.contains("start queue timeout"));
        assert_eq!(q.waiting(), 0);
        assert_eq!(q.stats.queue_timeouts, 1);
    }

    #[test]
    fn zero_means_unbounded() {
        let mut q = StartQueue::new(cfg(0));
        for n in 1..=10 {
            q.push(req(n, HostingType::BroadcastReceiver), 0);
        }
        assert_eq!(q.take_ready(0).fork.len(), 10);
    }
}
