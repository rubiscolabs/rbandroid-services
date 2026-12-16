//! The notification service's environment over the real package and permission services.

use std::sync::Arc;

use rbnotify::PackageInfo;
use rbsvc_notify::env::*;
use rbsvc_notify::NotifyServer;

use crate::permglue::PermGlue;
use crate::pmglue::Pkgs;

struct Packages(Arc<Pkgs>);

impl PackageSource for Packages {
    fn package_info(&self, pkg: &str, user_id: i32) -> Option<PackageInfo> {
        let a = self.0.app_info(pkg, user_id)?;
        Some(PackageInfo { name: pkg.into(), uid: a.uid, target_sdk: a.target_sdk_version, is_system: a.flags & 1 != 0, is_instant_app: false })
    }
    fn packages_for_uid(&self, uid: i32) -> Vec<String> {
        rbsvc_am::PackageQuery::packages_for_uid(&*self.0, uid)
    }
}

struct Perms(Arc<PermGlue>);

impl PermissionSource for Perms {
    fn has_permission(&self, permission: &str, uid: i32) -> bool {
        use rbsvc_pm::traits::PermissionHost;
        uid == 0 || uid == 1000 || self.0.check_uid_permission(uid, permission)
    }
}

pub fn build(pkgs: &Arc<Pkgs>, perms: &Arc<PermGlue>, pi: rbpi::svc::PendingIntentService) -> NotifyServer {
    let base = StaticEnv::new();
    let mut env = base.into_env();
    env.clock = Arc::new(SystemClock);
    env.packages = Arc::new(Packages(pkgs.clone()));
    env.permissions = Arc::new(Perms(perms.clone()));
    env.caller = Arc::new(BinderCaller);
    env.intents = Arc::new(rbpi::svc::NotifySender::new(pi));
    NotifyServer::new(env, rbnotify::Config::default())
}
