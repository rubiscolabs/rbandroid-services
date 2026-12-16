//! Readers must reject garbage with an error, never panic, and never allocate from a hostile count.

use rbabi_lifecycle::*;
use rbbinder::{Parcel, Parcelable};
use std::panic::{catch_unwind, AssertUnwindSafe};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn random_parcel(rng: &mut Rng) -> Parcel {
    let mut p = Parcel::new();
    let n = (rng.next() % 64) as usize;
    for _ in 0..n {
        let v = match rng.next() % 5 {
            0 => 0,
            1 => 1,
            2 => -1,
            3 => 0x7fff_ffff,
            _ => rng.next() as i32,
        };
        p.write_i32(v);
    }
    p.rewind();
    p
}

macro_rules! fuzz {
    ($name:ident, $t:ty) => {
        #[test]
        fn $name() {
            let mut rng = Rng(0x1234_5678_9abc_def1);
            for _ in 0..3000 {
                let mut p = random_parcel(&mut rng);
                let r = catch_unwind(AssertUnwindSafe(|| <$t>::read_from_parcel(&mut p)));
                assert!(r.is_ok(), "panic reading {}", stringify!($t));
            }
        }
    };
}

fuzz!(client_transaction, ClientTransaction);
fuzz!(result_info, ResultInfo);
fuzz!(referrer_intent, ReferrerIntent);
fuzz!(scene_transition_info, SceneTransitionInfo);
fuzz!(task_description, TaskDescription);
fuzz!(running_task_info, RunningTaskInfo);
fuzz!(recent_task_info, RecentTaskInfo);
fuzz!(root_task_info, RootTaskInfo);
fuzz!(pip_params, PictureInPictureParams);
fuzz!(wait_result, WaitResult);
fuzz!(size_configuration_buckets, SizeConfigurationBuckets);
fuzz!(handoff, HandoffActivityData);

#[test]
fn every_item_class_name_with_random_bodies_does_not_panic() {
    let classes = [
        items::class_name::LAUNCH_ACTIVITY,
        items::class_name::RESUME_ACTIVITY,
        items::class_name::PAUSE_ACTIVITY,
        items::class_name::STOP_ACTIVITY,
        items::class_name::DESTROY_ACTIVITY,
        items::class_name::START_ACTIVITY,
        items::class_name::NEW_INTENT,
        items::class_name::ACTIVITY_RESULT,
        items::class_name::ACTIVITY_RELAUNCH,
        items::class_name::ACTIVITY_CONFIGURATION_CHANGE,
        items::class_name::CONFIGURATION_CHANGE,
        items::class_name::TOP_RESUMED_ACTIVITY_CHANGE,
        items::class_name::MOVE_TO_DISPLAY,
        items::class_name::ENTER_PIP_REQUESTED,
        items::class_name::PIP_STATE_TRANSACTION,
        items::class_name::TRANSFER_SPLASH_SCREEN_VIEW_STATE,
        items::class_name::REFRESH_CALLBACK,
        items::class_name::WINDOW_STATE_RESIZE,
        items::class_name::WINDOW_STATE_INSETS_CONTROL_CHANGE,
        items::class_name::WINDOW_CONTEXT_INFO_CHANGE,
        items::class_name::WINDOW_CONTEXT_WINDOW_REMOVAL,
    ];
    let mut rng = Rng(77);
    for c in classes {
        for _ in 0..500 {
            let mut p = random_parcel(&mut rng);
            let r = catch_unwind(AssertUnwindSafe(|| ClientTransactionItem::read_body(c, &mut p)));
            assert!(r.is_ok(), "panic in {c}");
        }
    }
}
