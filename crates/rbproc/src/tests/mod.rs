//! Scenario tests. `common` has the fake world (package/permission databases, a "zygote" and
//! "app" simulator); the other modules mirror the Java classes they exercise.

mod common;
mod invariants;
mod lifecycle;
mod oom;
mod providers;
mod services;
mod uids;
