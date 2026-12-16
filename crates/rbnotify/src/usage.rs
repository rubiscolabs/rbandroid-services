//! `NotificationUsageStats` (the parts that influence behaviour): per package enqueue-rate estimator,
//! alert rate limiter, and counters (observable for tests and diagnostics).

use std::collections::HashMap;

use crate::consts::ALLOWED_ALERT_INTERVAL_MS;

/// `android.service.notification.RateEstimator`: exponentially weighted moving average of the
/// inter-arrival time.
#[derive(Debug, Clone)]
pub struct RateEstimator {
    last_event_ms: Option<i64>,
    interarrival_s: f64,
}

const RATE_ALPHA: f64 = 0.7;
const MINIMUM_DT: f64 = 0.0005;

impl Default for RateEstimator {
    fn default() -> Self {
        // assume something generous if we have no information
        RateEstimator { last_event_ms: None, interarrival_s: 1000.0 }
    }
}

impl RateEstimator {
    /// Update the estimate to account for an event that just happened.
    pub fn update(&mut self, now_ms: i64) {
        if self.last_event_ms.is_some() {
            self.interarrival_s = self.interarrival_estimate(now_ms);
        }
        self.last_event_ms = Some(now_ms);
    }
    /// The estimated rate (events per second) if there were a new event right now.
    pub fn rate(&self, now_ms: i64) -> f32 {
        match self.last_event_ms {
            None => 0.0,
            Some(_) => (1.0 / self.interarrival_estimate(now_ms)) as f32,
        }
    }
    fn interarrival_estimate(&self, now_ms: i64) -> f64 {
        let last = self.last_event_ms.unwrap_or(now_ms);
        let dt = (((now_ms - last) as f64) / 1000.0).max(MINIMUM_DT);
        RATE_ALPHA * self.interarrival_s + (1.0 - RATE_ALPHA) * dt
    }
}

/// Counters per package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageCounters {
    pub num_enqueued_by_app: u32,
    pub num_posted_by_app: u32,
    pub num_updated_by_app: u32,
    pub num_removed_by_app: u32,
    pub num_blocked: u32,
    pub num_quota_violations_rate: u32,
    pub num_quota_violations_count: u32,
    pub num_too_old: u32,
    pub num_alert_violations: u32,
    pub num_clicked: u32,
    pub num_dismissed_by_user: u32,
}

#[derive(Debug, Default)]
struct PkgStats {
    enqueue_rate: RateEstimator,
    last_alert_ms: i64,
    counters: PackageCounters,
}

#[derive(Debug, Default)]
pub(crate) struct UsageStats {
    pkgs: HashMap<String, PkgStats>,
}

impl UsageStats {
    fn p(&mut self, pkg: &str) -> &mut PkgStats {
        self.pkgs.entry(pkg.to_string()).or_default()
    }
    pub fn counters(&self, pkg: &str) -> PackageCounters {
        self.pkgs.get(pkg).map(|p| p.counters.clone()).unwrap_or_default()
    }
    pub fn enqueue_rate(&mut self, pkg: &str, now_ms: i64) -> f32 {
        self.p(pkg).enqueue_rate.rate(now_ms)
    }
    /// `registerEnqueuedByAppAndAccepted`: updates the rate *after* the check so an app slightly above
    /// the limit still gets some posts through.
    pub fn register_accepted(&mut self, pkg: &str, now_ms: i64) {
        self.p(pkg).enqueue_rate.update(now_ms);
    }
    pub fn register_enqueued(&mut self, pkg: &str) {
        self.p(pkg).counters.num_enqueued_by_app += 1;
    }
    pub fn register_posted(&mut self, pkg: &str) {
        self.p(pkg).counters.num_posted_by_app += 1;
    }
    pub fn register_updated(&mut self, pkg: &str) {
        self.p(pkg).counters.num_updated_by_app += 1;
    }
    pub fn register_removed_by_app(&mut self, pkg: &str) {
        self.p(pkg).counters.num_removed_by_app += 1;
    }
    pub fn register_blocked(&mut self, pkg: &str) {
        self.p(pkg).counters.num_blocked += 1;
    }
    pub fn register_over_rate(&mut self, pkg: &str) {
        self.p(pkg).counters.num_quota_violations_rate += 1;
    }
    pub fn register_over_count(&mut self, pkg: &str) {
        self.p(pkg).counters.num_quota_violations_count += 1;
    }
    pub fn register_too_old(&mut self, pkg: &str) {
        self.p(pkg).counters.num_too_old += 1;
    }
    pub fn register_clicked(&mut self, pkg: &str) {
        self.p(pkg).counters.num_clicked += 1;
    }
    pub fn register_dismissed(&mut self, pkg: &str) {
        self.p(pkg).counters.num_dismissed_by_user += 1;
    }
    /// `AlertRateLimiter.shouldRateLimitAlert`: at most one alert per package per second.
    pub fn is_alert_rate_limited(&mut self, pkg: &str, now_ms: i64) -> bool {
        let p = self.p(pkg);
        let since = now_ms - p.last_alert_ms;
        if since < 0 || since < ALLOWED_ALERT_INTERVAL_MS {
            p.counters.num_alert_violations += 1;
            return true;
        }
        p.last_alert_ms = now_ms;
        false
    }
}
