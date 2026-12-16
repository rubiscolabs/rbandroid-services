//! Android 16 QPR2 wire formats of the **activity lifecycle** conversation: what system_server sends
//! to an app inside `IApplicationThread.scheduleTransaction(ClientTransaction)` and the parcelables
//! of the `android.app.IActivityTaskManager` / `IActivityClientController` AIDLs that the generated
//! stubs in `rbifaces` cannot carry.
//!
//! * [`transaction`]: `ClientTransaction` (Android 16: one list of items, `writeParcelableList`) and
//!   the `scheduleTransaction` request.
//! * [`items`]: every `ClientTransactionItem` (`LaunchActivityItem`, `Resume/Pause/Stop/Destroy/Start`,
//!   `NewIntent`, `ActivityResult`, `ActivityRelaunch`, `ActivityConfigurationChange`, `ConfigurationChange`,
//!   `TopResumedActivityChange`, `MoveToDisplay`, `EnterPipRequested`, `PipStateTransaction`,
//!   `TransferSplashScreenViewState`, `RefreshCallback`, `WindowStateResize`, `WindowStateInsetsControlChange`,
//!   `WindowContextInfoChange`, `WindowContextWindowRemoval`) and the class-name registry.
//! * [`result`]: `ResultInfo`, `ReferrerIntent`, `SceneTransitionInfo`, `PictureInPictureUiState`.
//! * [`taskinfo`]: `RunningTaskInfo`, `RecentTaskInfo`, `RootTaskInfo` (`TaskInfo`), `TaskDescription`,
//!   `WindowContainerToken`, `PictureInPictureParams`, `WaitResult`, ...
//! * [`options`]: `ActivityOptions` (a `Bundle` wrapper: the key set and the decoded values).
//! * [`misc`]: `HandoffActivityData`, `SizeConfigurationBuckets`, the `activityStopped` arguments.
//!
//! Spec: `docs/abi/android16/lifecycle.md`. Reference: `frameworks/base/core/java/android/app/
//! servertransaction/*.java` of `android16-qpr2-release`.

pub mod items;
pub mod misc;
pub mod options;
pub mod result;
pub mod taskinfo;
pub mod transaction;
pub mod util;

pub use items::*;
pub use misc::{ActivityStoppedArgs, HandoffActivityData, SizeConfigurationBuckets};
pub use options::ActivityOptions;
pub use result::{PictureInPictureUiState, ReferrerIntent, ResultInfo, SceneTransitionInfo};
pub use taskinfo::*;
pub use transaction::{
    ClientTransaction, APPLICATION_THREAD_DESCRIPTOR, SCHEDULE_TRANSACTION, SCHEDULE_ENTER_ANIMATION_COMPLETE, read_schedule_transaction, schedule_enter_animation_complete, schedule_enter_animation_complete_request,
    schedule_transaction, schedule_transaction_request,
};
pub use util::BinderRef;

/// Teaches `rbabi_intent::ClassRegistry` the binder-only classes this crate's types put in
/// `Bundle`s (`ActivityOptions` carries `WindowContainerToken`s): call once at start-up.
pub fn register_classes() {
    use rbabi_intent::registry::{ClassKind, ClassRegistry};
    ClassRegistry::register_global("android.window.WindowContainerToken", ClassKind::SingleBinder);
}
