//! The real [`Scheduler`]: one thread sleeping until the earliest requested uptime.

use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::Duration;

use crate::traits::{Clock, Scheduler, Ticker};

struct Shared {
    at: Mutex<Option<u64>>,
    cv: Condvar,
    ticker: Mutex<Option<Weak<dyn Ticker>>>,
    stop: Mutex<bool>,
}

pub struct ThreadScheduler {
    shared: Arc<Shared>,
}

impl ThreadScheduler {
    pub fn new(clock: Arc<dyn Clock>) -> Arc<ThreadScheduler> {
        let shared = Arc::new(Shared { at: Mutex::new(None), cv: Condvar::new(), ticker: Mutex::new(None), stop: Mutex::new(false) });
        let s2 = shared.clone();
        thread::Builder::new()
            .name("rbam-timer".into())
            .spawn(move || loop {
                let mut at = s2.at.lock().unwrap();
                loop {
                    if *s2.stop.lock().unwrap() {
                        return;
                    }
                    match *at {
                        None => at = s2.cv.wait(at).unwrap(),
                        Some(t) => {
                            let now = clock.uptime_ms();
                            if now >= t {
                                *at = None;
                                break;
                            }
                            at = s2.cv.wait_timeout(at, Duration::from_millis(t - now)).unwrap().0;
                        }
                    }
                }
                drop(at);
                let t = s2.ticker.lock().unwrap().as_ref().and_then(|w| w.upgrade());
                if let Some(t) = t {
                    t.tick();
                }
            })
            .expect("timer thread");
        Arc::new(ThreadScheduler { shared })
    }
}

impl Drop for ThreadScheduler {
    fn drop(&mut self) {
        *self.shared.stop.lock().unwrap() = true;
        self.shared.cv.notify_all();
    }
}

impl Scheduler for ThreadScheduler {
    fn arm(&self, at_ms: Option<u64>) {
        let mut at = self.shared.at.lock().unwrap();
        if *at != at_ms {
            *at = at_ms;
            self.shared.cv.notify_all();
        }
    }
    fn set_ticker(&self, t: Weak<dyn Ticker>) {
        *self.shared.ticker.lock().unwrap() = Some(t);
    }
}
