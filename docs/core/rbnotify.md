# rbnotify: the core of `NotificationManagerService`

Crate `crates/rbnotify` (std only, no dependencies, no binder, no threads, no clock, no filesystem).
It replaces Android 16 QPR2's `NotificationManagerService` for Rubisco: apps use the real
`NotificationManager` (framework.jar) against it, the **Rubisco shell is the one privileged
`NotificationListenerService`** (SystemUI's role) and draws the notification UI, toasts and heads-up.
Reference: `android/src/frameworks_base/services/core/java/com/android/server/notification/*` and
`core/java/android/app/{NotificationManager,Notification,NotificationChannel(Group),INotificationManager.aidl}`,
`core/java/android/service/notification/*`.

```
app (NotificationManager)                          Rubisco shell (privileged listener, STATUS_BAR_SERVICE)
      | binder INotificationManager                      ^  INotificationListener callbacks / own queries
      v                                                  |
  binder adapter  ---- &mut dyn Host + Caller ---->  NotificationService  ---- Effect (via Host::emit) ---->  adapter
  (written by the integrator)                         (this crate)
```

## How the adapter drives it

* One `NotificationService` (`NotificationService::new(Config)`), called from one thread at a time (the adapter
  serialises binder threads with a mutex, or posts to one thread).
* Every call takes `host: &mut dyn Host` (queries + effect sink, see below) and, when Android uses
  `Binder.getCallingUid()/Pid()`, a `Caller { uid, pid }`. Errors are `NotifyError { kind, message }` where `kind`
  is the Java exception (`IllegalArgument`, `Security`, `IllegalState`, `NullPointer`) and `message` the exact text
  Android uses; the adapter writes it with the usual `Status::exception` header.
* **Time**: nothing sleeps. `Host::now_ms()` (wall) and `Host::elapsed_ms()` (monotonic) are read at each call.
  Call `service.tick(host)` when the clock reaches `service.next_deadline_ms(wall - elapsed)` (notification
  timeouts, snooze alarms, toast durations, window-token kill timers, the 3 s forced-grouping re-evaluations, the
  200 ms delayed cancel after an action click). `tick` is idempotent and cheap.
* **Persistence**: `Effect::PolicyDirty` is emitted once per clean-to-dirty transition; the adapter then (debounced)
  calls `service.save(&mut store)` (`Store` trait; `MemoryStore` is provided). At startup call `service.load(store)`.
  Format: `to_text()` / `restore_from_text()`, a line based `tag key=value ...` text (percent-escaped), see
  `src/textfmt.rs`. Persisted: package prefs, channels, groups, delegates, zen mode/policy/rules/policy access,
  hide-silent-icons. Not persisted (like Android): notifications, snoozed records, toasts, listeners.
* Notifications are *not* stored by the shell: it receives `ListenerEvent::Posted/Removed/RankingUpdate` effects and
  can pull `get_active_notifications_from_listener` / `ranking_for` (also `active_notifications()` for in-process use).

## The `Host` trait (what the service asks the world)

Defaults are permissive; a fake/adapter overrides what it knows. Queries:

| method | Android source |
|---|---|
| `now_ms`, `elapsed_ms` | `System.currentTimeMillis`, `SystemClock.elapsedRealtime` |
| `package_info(pkg, user) -> Option<PackageInfo{name,uid,target_sdk,is_system,is_instant_app}>` | `PackageManager.getApplicationInfoAsUser` (also decides "package/uid matching": `package_for_uid(uid, pkg)` is derived from it) |
| `packages_for_uid(uid)` | `getPackagesForUid` |
| `is_package_suspended(pkg,user)` | suspended / distracting-package `HIDE_NOTIFICATIONS` |
| `has_permission(perm, uid)` | `Context.checkPermission(perm, -1, uid)`: `STATUS_BAR_SERVICE`, `MANAGE_NOTIFICATIONS`, `POST_NOTIFICATIONS`, `USE_FULL_SCREEN_INTENT`, `UNLIMITED_TOASTS`, `USE_COLORIZED_NOTIFICATIONS`, `INTERACT_ACROSS_USERS(_FULL)`, `MANAGE_TOAST_RATE_LIMITING` |
| `post_notifications_permission(pkg,uid) -> Granted / DeniedByUser / DeniedDefault` | `PermissionHelper`: pre-33 apps (targetSdk < 33) are enabled unless `DeniedByUser`; default impl derives it from `has_permission` |
| `is_post_notifications_user_set/fixed` | `PermissionHelper.isPermissionUserSet/Fixed` |
| `has_requested_permission(pkg,user,perm)` | manifest request (`makeStickyHun`) |
| `is_uid_foreground(uid)` | `ActivityManager.getUidImportance == FOREGROUND` (toasts) |
| `is_package_in_foreground_for_toast(uid)` | `mAtm.hasResumedActivity(uid)` |
| `foreground_service_policy(pkg,tag,id,user,has_fgs_flag) -> NotForegroundService / ShowImmediately / UpdateOnly` | `ActivityManagerInternal.applyForegroundServiceNotification` |
| `has_foreground_service_notification(pkg,user,channel)` | `ActivityManagerInternal.hasForegroundServiceNotification` (channel deletion guard) |
| `is_foreground_service_notification(pkg,user,tag,id)` | running FGS notification: apps cannot cancel it |
| `is_user_initiated_job_notification(pkg,user,id)` | `JobSchedulerInternal.isNotificationAssociatedWithAnyUserInitiatedJobs` |
| `setting(key)` | `enabled_notification_listeners`, `show_notification_channel_warnings`, `max_notification_enqueue_rate` |
| `contact_affinity(user, people) -> 0 / 0.5 contact / 1.0 starred` | `ValidateNotificationPeople` |
| `is_in_call()`, `is_default_phone_app(pkg)` | telecom |
| `autogroup_summary_icon(pkg)` | `GroupHelper.getMonochromeAppIcon` (aggregate summary icon when the children's icons differ; default `GENERIC_SUMMARY_ICON`) |
| settings `notification_cooldown_enabled`, `notification_cooldown_all` (default 1) | polite notifications user settings |
| `has_permission(RECEIVE_EMERGENCY_BROADCAST / POST_PROMOTED_NOTIFICATIONS, uid)` | polite exemption / promoted ongoing |

Effects (`Host::emit(Effect)`), in the order Android performs the calls:

| `Effect` | what the adapter does |
|---|---|
| `Listener { listener, event }` | call that listener binder (see "INotificationListener" below) |
| `Alert(Alert{key,package,user_id,sound,audio_usage,vibrate,volume,insistent,light,in_call})` | play sound / vibrate / LED for the shell (`volume` = polite cooldown factor 1.0/0.3/0.0 applied to sound and vibration, `sound` is a uri, `vibrate = Some(None)` = default effect, `Some(Some(pattern))`) |
| `ClearAlert { key }` | stop that notification's sound/vibration/light (`clearEffectsLocked`) |
| `SendPendingIntent { intent, package, kind: Delete }` | send `Notification.deleteIntent` as the system (`sendDeleteIntent`) |
| `ToastShow(..)` / `ToastHide(..)` | text toast: the shell draws it / removes it and reports `ITransientNotificationCallback.onToastShown/onToastHidden`; custom toast: `ITransientNotification.show(windowToken)` / `.hide()` on `CallbackRef` |
| `AddToastWindowToken` / `RemoveToastWindowToken` | `WindowManagerInternal.addWindowToken(TYPE_TOAST)` / `removeWindowToken(removeWindows = true)` |
| `DeveloperWarning { uid, text }` | "Failed to post notification on channel" toast (`doChannelWarningToast`) |
| `PolicyDirty` | schedule `service.save(store)` |
| `Broadcast(..)` | `ACTION_APP_BLOCK_STATE_CHANGED`, `ACTION_NOTIFICATION_CHANNEL_BLOCK_STATE_CHANGED`, `..._GROUP_BLOCK_STATE_CHANGED`, `ACTION_INTERRUPTION_FILTER_CHANGED`, `ACTION_NOTIFICATION_POLICY_CHANGED` (explicit `package` where Android sets `setPackage`) |
| `BindListener / UnbindListener { component, user_id }` | bind/unbind an NLS service (`ManagedServices.rebindServices`); the service then calls `register_listener` |
| `SetNotificationPermission { package, user_id, granted, user_set }` | `PermissionHelper.setNotificationPermission`; afterwards call `on_notification_permission_changed` |
| `SetPostPromotedNotificationsPermission { package, user_id, granted }` | grant/revoke `POST_PROMOTED_NOTIFICATIONS` (`setCanBePromoted`) |
| `WriteSetting { key, value }` | write `Settings.Secure` (`enabled_notification_listeners`) |
| `CrashApp` | reserved (`onNotificationError` for an invalid FGS notification) |

## Binder methods the adapter must answer

### `INotificationManager` (core/java/android/app/INotificationManager.aidl)

`caller` = `Binder.getCallingUid()/Pid()`. `host` is passed to all. `NResult<T>` = `Result<T, NotifyError>`.

| AIDL method | `NotificationService` method |
|---|---|
| `enqueueNotificationWithTag(pkg, opPkg, tag, id, Notification, userId)` | `enqueue_notification_with_tag(host, caller, Option<&str> pkg, Option<&str> opPkg, tag, id, Option<NotificationData>, userId) -> NResult<EnqueueOutcome>` (adapter decodes the parcelable into `NotificationData`, see below) |
| `cancelNotificationWithTag(pkg, opPkg, tag, id, userId)` | `cancel_notification_with_tag` |
| `cancelAllNotifications(pkg, userId)` | `cancel_all_notifications` |
| `enqueueToast(pkg, token, ITransientNotification, duration, isUiContext, displayId)` | `enqueue_toast(.., Option<ToastToken>, Option<CallbackRef>, duration, displayId) -> NResult<bool>` |
| `enqueueTextToast(pkg, token, text, duration, isUiContext, displayId, ITransientNotificationCallback)` | `enqueue_text_toast` |
| `cancelToast(pkg, token)`, `finishToken(pkg, token)` | `cancel_toast`, `finish_token` (adapter maps each `IBinder token` to a stable `ToastToken(u64)`, callback binders to `CallbackRef`) |
| `setToastRateLimitingEnabled(enable)` | `set_toast_rate_limiting_enabled` |
| `createNotificationChannels(pkg, list)` | `create_notification_channels` |
| `createNotificationChannelsForPackage(pkg, uid, list)` | `create_notification_channels_for_package` |
| `createNotificationChannelGroups(pkg, list)` | `create_notification_channel_groups` |
| `updateNotificationChannelGroupForPackage(pkg, uid, group)` | `update_notification_channel_group_for_package` |
| `updateNotificationChannelForPackage(pkg, uid, channel)` | `update_notification_channel_for_package` |
| `unlockNotificationChannel(pkg, uid, id)` / `unlockAllNotificationChannels()` | `unlock_notification_channel` / `unlock_all_notification_channels` |
| `getNotificationChannel(callingPkg, userId, pkg, id)` | `get_notification_channel` |
| `getConversationNotificationChannel(callingPkg, userId, pkg, id, returnParent, conversationId)` | `get_conversation_notification_channel` |
| `getNotificationChannelForPackage(pkg, uid, id, conversationId, includeDeleted)` | `get_notification_channel_for_package` |
| `createConversationNotificationChannelForPackage(pkg, uid, parent, conversationId)` | `create_conversation_notification_channel_for_package` |
| `deleteNotificationChannel(pkg, id)` | `delete_notification_channel` |
| `getNotificationChannels(callingPkg, targetPkg, userId)` | `get_notification_channels` |
| `getNotificationChannelsForPackage(pkg, uid, includeDeleted)` / `getNumNotificationChannelsForPackage` | `get_notification_channels_for_package` / `get_num_notification_channels_for_package` |
| `getDeletedChannelCount`, `getBlockedChannelCount`, `onlyHasDefaultChannel` | `get_deleted_channel_count`, `get_blocked_channel_count`, `only_has_default_channel` |
| `getNotificationChannelGroups(pkg)`, `getNotificationChannelGroup(pkg, id)`, `getNotificationChannelGroupsWithoutChannels(pkg)`, `getNotificationChannelGroupsForPackage(pkg, uid, includeDeleted)` | `get_notification_channel_groups`, `get_notification_channel_group`, `get_notification_channel_groups_without_channels`, `get_notification_channel_groups_for_package` |
| `deleteNotificationChannelGroup(pkg, id)` | `delete_notification_channel_group` |
| `areChannelsBypassingDnd()`, `getNotificationChannelsBypassingDnd(pkg, uid)`, `getPackagesBypassingDnd(userId)`, `getPackagesWithAnyChannels(userId)` | `are_channels_bypassing_dnd`, `get_notification_channels_bypassing_dnd`, `get_packages_bypassing_dnd`, `get_packages_with_any_channels` |
| `areNotificationsEnabled(pkg)`, `areNotificationsEnabledForPackage(pkg, uid)` | `are_notifications_enabled`, `are_notifications_enabled_for_package` |
| `setNotificationsEnabledForPackage(pkg, uid, enabled)` / `...WithImportanceLockForPackage` | `set_notifications_enabled_for_package` (+ call `on_notification_permission_changed(pkg, user)` once the permission changed) |
| `isImportanceLocked(pkg, uid)` | `is_importance_locked` |
| `canShowBadge`, `setShowBadge` | `can_show_badge`, `set_show_badge` |
| `setBubblesAllowed`, `getBubblePreferenceForPackage` (`areBubblesAllowed`) | `set_bubbles_allowed`, `get_bubble_preference_for_package` |
| `shouldHideSilentStatusIcons`, `setHideSilentStatusIcons` | `should_hide_silent_status_icons`, `set_hide_silent_status_icons` |
| `setNotificationDelegate(callingPkg, delegate)`, `getNotificationDelegate`, `canNotifyAsPackage(callingPkg, targetPkg, userId)` | `set_notification_delegate`, `get_notification_delegate`, `can_notify_as_package` |
| `getAppActiveNotifications(callingPkg, userId)` (`NotificationManager.getActiveNotifications`) | `get_app_active_notifications` (returns `ShellNotification`s; the adapter returns the stored parcelables with flags patched) |
| `getActiveNotifications*`, `getHistoricalNotifications*` | `active_notifications()` / `get_historical_notifications(count, include_snoozed)` (system callers) |
| `silenceNotificationSound()` | adapter: `Effect::ClearAlert` is emitted per key on removal; for the global silence the shell stops its own player |
| `registerListener(listener, component, userid)` / `unregisterListener(listener, userid)` | `register_listener(host, caller, ListenerId, component, user)` / `unregister_listener` (adapter assigns a `ListenerId` per listener binder; binder death -> `on_listener_died`) |
| `cancelNotificationFromListener(token, pkg, tag, id)` | `cancel_notification_from_listener` |
| `cancelNotificationsFromListener(token, keys)` | `cancel_notifications_from_listener(.., Option<&[String]>)` (`None` = all) |
| `snoozeNotificationUntilContextFromListener(token, key, criterion)` | `snooze_notification_until_context_from_listener` |
| `snoozeNotificationUntilFromListener(token, key, duration)` | `snooze_notification_until_from_listener` (the argument is a *duration* in ms despite the name) |
| `unsnoozeNotificationFromAssistant/FromSystemListener(token, key)` | `unsnooze_notification_from_listener` |
| `setNotificationsShownFromListener(token, keys)` | `set_notifications_shown_from_listener` |
| `getActiveNotificationsFromListener(token, keys, trim)` | `get_active_notifications_from_listener(listener, Option<&[String]>)` (`trim` is applied by the adapter when building `StatusBarNotification`) |
| `getSnoozedNotificationsFromListener(token, trim)` | `get_snoozed_notifications_from_listener` |
| `setOnNotificationPostedTrimFromListener(token, trim)` | `set_on_notification_posted_trim_from_listener` (value readable through `ListenerInfo.trim`) |
| `requestHintsFromListener`, `clearRequestedListenerHints`, `getHintsFromListener(NoToken)` | `request_hints_from_listener`, `clear_requested_listener_hints`, `get_hints_from_listener` / `listener_hints()` |
| `requestInterruptionFilterFromListener`, `getInterruptionFilterFromListener` | `request_interruption_filter_from_listener`, `get_interruption_filter_from_listener` |
| `getEnabledNotificationListeners(userId)`, `getEnabledNotificationListenerPackages()`, `hasEnabledNotificationListener(pkg, userId)`, `isNotificationListenerAccessGranted(component)` | `get_enabled_notification_listeners`, `get_enabled_notification_listener_packages`, `has_enabled_notification_listener`, `is_notification_listener_access_granted` |
| `setNotificationListenerAccessGranted(component, enabled, userSet)` (and `...ForUser`) | `set_notification_listener_access_granted` |
| `setCanBePromoted(pkg, uid, promote, fromUser)`, `appCanBePromoted(pkg, uid)`, `canBePromoted(pkg)` | `set_can_be_promoted`, `can_be_promoted` |
| `getZenMode()`, `setZenMode(mode, conditionId, reason, fromUser)` | `get_zen_mode`, `set_zen_mode` |
| (`NotificationManager.getCurrentInterruptionFilter` = `getZenMode` mapped) / `setInterruptionFilter(pkg, filter, fromUser)` | `get_current_interruption_filter` / `set_interruption_filter` |
| `getNotificationPolicy(pkg)`, `getConsolidatedNotificationPolicy()`, `setNotificationPolicy(pkg, policy, fromUser)` | `get_notification_policy`, `get_consolidated_notification_policy`, `set_notification_policy` |
| `isNotificationPolicyAccessGranted(pkg)`, `setNotificationPolicyAccessGranted(pkg, granted)` (and `...ForUser`, `...ForPackage`) | `is_notification_policy_access_granted`, `set_notification_policy_access_granted` |
| `matchesCallFilter(extras)` | `matches_call_filter(host, people, now)` |
| `addAutomaticZenRule`, `updateAutomaticZenRule`, `removeAutomaticZenRule(s)`, `getAutomaticZenRule(s)`, `getRuleInstanceCount`, `setAutomaticZenRuleState` | `add_automatic_zen_rule`, `update_automatic_zen_rule`, `remove_automatic_zen_rule(s)`, `get_automatic_zen_rule(s)`, `get_rule_instance_count`, `set_automatic_zen_rule_state` (stored, never evaluated) |
| `getBackupPayload(user)` / `applyRestore(payload, user)` | `to_text().into_bytes()` / `restore_from_text` |
| `clearData(pkg, uid, fromApp)` | `clear_data` |

Callbacks from the rest of the system the adapter must forward (Android: `NotificationDelegate`, broadcasts, internal
interfaces): `notification_clicked(key)`, `notification_cleared(key, fromBundle)`, `clear_all(userId)`,
`notification_direct_replied(key)`, `notification_smart_reply_sent(key)`, `notification_action_clicked(key)`,
`notification_expansion_changed(key, userAction, expanded)` (the shell's status-bar calls, all require system or
`STATUS_BAR_SERVICE`; replies start the lifetime extension, clicks/expansions end polite cooldowns);
`on_avalanche_trigger()` (boot completed, airplane mode turned off, user switched, managed profile available); `enqueue_notification_from_foreground_service(...)`
(AMS posts the FGS notification, `byForegroundService = true`), `remove_foreground_service_flag(pkg, id, user)` /
`remove_user_initiated_job_flag` (service stopped being foreground); `on_notification_permission_changed(pkg, user)`
(AppOps `OP_POST_NOTIFICATION` callback); `on_package_removed(pkg, uid, user)`; `on_package_suspension_changed`;
`on_user_stopped(user)`; `on_toast_callback_dead(token)`; `on_listener_died(listener)`.

Not implemented (answer from the adapter with the neutral value in parentheses): assistant/NAS calls
(`getAllowedAssistantAdjustments`, `applyAdjustmentFromAssistant`, `setAdjustmentTypeSupported*`..., empty/ignore),
`isInCall`/`hasSentValidMsg`/`isInInvalidMsgState`/`hasUserDemotedInvalidMsgApp`/`hasSentValidBubble`/`setInvalidMsgAppDemoted`
(false), `getConversations*` (empty), `getRecentBlockedNotificationChannelGroupsForPackage` (empty),
`getNotificationHistory`/`deleteNotificationHistoryItem` (empty/no-op), `isPackagePaused` (`Host::is_package_suspended`),
`isPermissionFixed` (`Host::is_post_notifications_fixed`), `getPackageImportance`, `getEffectsSuppressor` (null),
`requestBindListener/Unbind*`, `requestBindProvider/UnbindProvider`, `notifyConditions`, `isSystemConditionProviderEnabled`
(false), `canUseFullScreenIntent` (`has_permission(USE_FULL_SCREEN_INTENT)` or targetSdk < 29), `setPrivateNotificationsAllowed`,
`getPrivateNotificationsAllowed`, `pullStats`, listener filters (`getListenerFilter` default allow-all),
`registerCallNotificationEventListener` (`callstyle_callback_api` is ON: the call-event listeners are not modelled),
`setManualZenModeDeviceEffects`, `getDefaultZenPolicy`, `getZenModeConfig`, `getAllowedClassificationTypes`.

### `INotificationListener` callbacks (`Effect::Listener { listener, event }`)

| `ListenerEvent` | callback to send |
|---|---|
| `Connected { ranking }` | `onListenerConnected(NotificationRankingUpdate)`; the listener then calls `getActiveNotificationsFromListener` |
| `Disconnected` | `onListenerDisconnected` (access revoked) / unbind |
| `Posted { notification, ranking }` | `onNotificationPostedFull(sbn, update)` (or the holder variant) |
| `Removed { notification, ranking, reason }` | `onNotificationRemovedFull(sbn, update, stats, reason)` (`stats`: empty `NotificationStats`) |
| `RankingUpdate { ranking }` | `onNotificationRankingUpdate(update)` |
| `HintsChanged { hints }` | `onListenerHintsChanged` |
| `InterruptionFilterChanged { filter }` | `onInterruptionFilterChanged` |
| `ChannelModification { package, user_id, channel, modification_type }` | `onNotificationChannelModification` (1 added / 2 updated / 3 deleted) |
| `ChannelGroupModification {..}` | `onNotificationChannelGroupModification` |
| `StatusBarIconsBehaviorChanged { hide_silent_status_icons }` | `onStatusBarIconsBehaviorChanged` |

The shell, being in-process or a thin client, can instead consume the events directly: `Posted/Removed` carry an
`Arc<ShellNotification>`. A third party `NotificationListenerService` app gets the binder callbacks and builds
`StatusBarNotification` from `ShellNotification` (`package`, `op_package`, `id`, `tag`, `uid`, `initial_pid`, `user_id`,
`post_time_ms`, `override_group_key`) plus the stored `Notification` parcelable whose `flags` are replaced by
`ShellNotification.flags`.

`NotificationRankingUpdate`: `RankingUpdate.rankings` is the ordered visible list (index = `rank`); each `Ranking`
has key, rank, `matches_interruption_filter`, `visibility_override`, `suppressed_visual_effects`, `importance`,
`importance_explanation`, `override_group_key`, `channel`, `is_ambient()` (importance < LOW), `can_show_badge`,
`can_bubble`, `is_suspended`, `last_audibly_alerted_ms`, `is_noisy`, `is_conversation`, `is_bubble`, `user_sentiment`
(0), and the empty assistant fields (people, snooze criteria, smart actions/replies). A `RankingUpdate` effect is
only sent when something the listener can see changed (`Ranking::same_for_update`, the fields of
`NotificationRecordExtractorData.hasDiffForRankingLocked`).

### Toast callbacks

`ToastShow` for a text toast: the shell draws `text`; when it shows/hides it, call
`ITransientNotificationCallback.onToastShown/onToastHidden` on `callback` if present. For a custom toast call
`ITransientNotification.show(windowToken)` on the `CallbackRef` (window token = `window_token` registered through
`AddToastWindowToken`), and `hide()` on `ToastHide.custom_callback`. If that call fails (dead binder) call
`on_toast_callback_dead(token)`.

## Filling `NotificationData` (the adapter's decode of `android.app.Notification`)

`NotificationData` (src/types.rs) is flat on purpose. Decode once per `enqueueNotificationWithTag`:

* identity/behaviour: `flags`, `channel_id` (`getChannelId`), `group`, `sort_key`, `group_alert_behavior`, `category`,
  `priority`, `visibility`, `color`, `number`, `shortcut_id`, `when_ms` + `has_app_provided_when`
  (`Notification.hasAppProvidedWhen`), `timeout_after_ms`, `defaults`, `foreground_service_type`
* icons/intents: `small_icon` (after `fixLegacySmallIcon`: `None` only if the app really set none), `large_icon`,
  `content_intent`, `delete_intent`, `full_screen_intent` as `PendingIntentRef { handle, immutable }`
  (`immutable` = `PendingIntent.FLAG_IMMUTABLE`, needed for the "must be mutable" checks), `bubble`, `public_version`
* text (extras): `android.title`, `.text`, `.subText`, `.infoText`, `.summaryText`, `.bigText`, `.title.big`,
  `tickerText`, `.textLines`, progress (`.progress/.progressMax/.progressIndeterminate`), `.showWhen`,
  `.showChronometer`, `.chronometerCountDown`, `.picture/.pictureIcon`
* style: `StyleKind::from_template(extras["android.template"])`, plus `messaging` (title, user, group flag, messages with
  sender name/key/icon, data uri; history), `media` (`EXTRA_MEDIA_SESSION` token, `EXTRA_COMPACT_ACTIONS`),
  `call` (`CallStyle` type/person/verification)
* `actions`: title, icon, `intent`, `remote_inputs` (resultKey, label, choices, allowFreeForm, allowed MIME types,
  editChoicesBeforeSending; data-only ones included, `is_data_only()` derives), `semantic_action`, `is_contextual`
* `people`, `custom_views` (presence of `contentView/bigContentView/headsUpContentView`, also of the public version)
* pre-channel alert description (used only for pre-O apps): `sound`, `audio_usage`, `vibrate`, `lights`
* `parcel` (handle to the **whole** `Notification` parcelable, kept by the adapter), `extras` (handle to the extras
  Bundle): returned untouched in every `ShellNotification.data`, so nothing the app sent is lost even if the flat
  decode ignores it (RemoteViews, custom styles, extras of extenders...).

The service adjusts `flags` (and may clear `full_screen_intent`, set `content_intent`, default `timeout_after_ms`)
like `fixNotification`; `ShellNotification.flags/.data` hold the adjusted values. The adapter must write them back
into the `Notification` it hands to listeners / `getActiveNotifications` callers and strip
`MEDIA_CONTENT_CONTROL`-gated remote-device extras, `SUBSTITUTE_NOTIFICATION_APP_NAME`, `HIDE_STATUS_BAR_NOTIFICATION`
and similar permission gated extras from the extras Bundle itself (the core cannot see inside the blob; see
Deliberately different).

## What is implemented (and where)

| area | file | Android source |
|---|---|---|
| enqueue pipeline, post, attention (alerts), signals, autogroup execution | `src/enqueue.rs` | `NotificationManagerService` (`enqueueNotificationInternal`, `fixNotification`, `checkDisqualifyingFeatures`, `EnqueueNotificationRunnable`, `PostNotificationRunnable`, `isVisuallyInterruptive`), `NotificationAttentionHelper`, `NotificationRecord` |
| records | `src/record.rs` | `NotificationRecord`, `StatusBarNotification` (keys `user|pkg|id|tag|uid`, group keys) |
| cancel/clear/snooze/time/package events | `src/cancel.rs` | `CancelNotificationRunnable`, `cancelAllNotificationsInt`, `cancelAllLocked`, `cancelGroupChildrenLocked`, `SnoozeNotificationRunnable`, `TimeToLiveHelper`, `NotificationDelegate` |
| channels, groups, package prefs, persistence text | `src/prefs.rs`, `src/channel.rs`, `src/channels_api.rs` | `PreferencesHelper`, `NotificationChannel(Group)`, `PermissionHelper` |
| forced grouping | `src/group.rs`, `src/enqueue.rs` (execution) | `GroupHelper` (force_grouping path), `createAutoGroupSummary`, `addAutogroupKeyLocked`, `convertSummaryToNotificationLocked` |
| polite notifications | `src/polite.rs` | `NotificationAttentionHelper.PolitenessStrategy/StrategyPerApp/StrategyAvalanche` |
| ranking, sort, rank updates | `src/ranking.rs`, `src/listeners.rs` | `RankingHelper.sort`, `GlobalSortKeyComparator`, `NotificationTimeComparator`, `makeRankingUpdateLocked`, `NotificationRecordExtractorData` |
| listeners, hints, access list | `src/listeners.rs` | `ManagedServices`, `NotificationListeners` |
| DND | `src/zen.rs`, `src/misc_api.rs` | `ZenModeFiltering`, `ZenModeHelper` (reduced), `ZenModeExtractor`, `PriorityExtractor` |
| toasts | `src/toast.rs`, `src/misc_api.rs` | `enqueueToast`, `showNextToastLocked`, `scheduleDurationReachedLocked`, `ToastRecord`/`TextToastRecord`/`CustomToastRecord`, `MultiRateLimiter` |
| snooze | `src/snooze.rs` | `SnoozeHelper` |
| rate/alert limiter, counters | `src/usage.rs` | `NotificationUsageStats`, `RateEstimator`, `AlertRateLimiter` |
| text codec | `src/textfmt.rs` | (ours) |

Key rules reproduced (each is covered by a test; forced grouping, lifetime extension, polite notifications and promoted ongoing are described in the aconfig table below): exception kinds/messages (`null not allowed: pkg=..`, `Caller X:uid
cannot post for pkg P in user U`, `Caller X:uid trying to post for invalid pkg P in user U`, `Invalid notification (no valid
small icon): ...`, `<key> Not posted. PendingIntents attached to actions with remote inputs must be mutable`, bubbles, CallStyle,
`Instant app P cannot create notifications`, `Package P is not owned by uid N`, `Notification policy access denied`,
`Cannot delete default channel`, `Not allowed to delete channel C with a foreground service`, `Reserved id`,
`Invalid importance level`, `Channel does not exist`, `Limit exceed; cannot create more channels`, `Invalid filter: N`);
silent drops (no channel + developer warning, blocked app/channel/group, rate limit 5/s via `RateEstimator`, 50 per package,
snoozed, older than 14 days, FGS `UPDATE_ONLY`); 3 day default timeout (`REASON_TIMEOUT`, never for FGS/UIJ);
FGS flag stripping / `NO_CLEAR` / `AUTO_CANCEL` removal; `NO_DISMISS` for ongoing media/call; media `NO_CLEAR` for targetSdk >= 35;
full-screen-intent downgrade; app cancel cannot touch FGS/UIJ/autogroup summaries; user clear only refused by `NO_DISMISS`;
click cancels only `AUTO_CANCEL` (never FGS/UIJ/bubble); listener cancel refuses ongoing; clear-all skips ongoing/no-clear
and cancels summaries before children; summary cancel cancels children (`REASON_GROUP_SUMMARY_CANCELED`); channel deletion
soft-deletes and cancels (`REASON_CHANNEL_REMOVED`), blocking cancels (`REASON_CHANNEL_BANNED`); apps may only lower
importance while `user_locked_fields == 0`; user updates lock changed fields; bypass-DND only with DND access.

## Shipped aconfig flags (checked with `tools/android/aconfig.py` on the image, all READ_ONLY)

| flag | value | what the core does |
|---|---|---|
| `android.service.notification.notification_force_grouping` | TRUE | forced grouping implemented (`src/group.rs`): aggregate groups per section, summaries, delayed passes. The classic `ranker_group` autogroup is gone. |
| `com.android.server.notification.notification_force_group_singletons` | TRUE | sparse groups (>= 6 groups of < 3 children in a section) aggregated; their summaries removed and cached (`CachedSummary`) |
| `android.service.notification.notification_regroup_on_classification` / `notification_classification` / `android.app.notification_classification_ui` | TRUE | channel updates regroup (`onChannelUpdated`, 3 s). Bundle sections (promotions/social/news/recs) need a notification assistant to classify and never occur, so rankings carry no classification fields; reserved channel ids only mean "apps cannot post to or delete them" |
| `notification_force_group_conversations` | not present = off | conversations are not groupable |
| `android.app.lifetime_extension_refactor` | TRUE | implemented: direct/smart reply sets `FLAG_LIFETIME_EXTENDED_BY_DIRECT_REPLY`; apps, listeners and timeouts cannot cancel such a notification; a refused app cancel re-posts it silently to system UI listeners only (`maybeNotifySystemUiListenerLifetimeExtendedLocked`, once per extension); click cancels it regardless of `AUTO_CANCEL`; action click schedules a 200 ms cancel that an app update voids |
| `com.android.server.notification.polite_notifications`, `cross_app_polite_notifications`, `polite_notifications_attn_update` | TRUE | implemented (`src/polite.rs`): per channel/app cooldown (60 s / 10 s, volume 30 % / 0), exemptions, counter reset, avalanche strategy (120 s) |
| `android.app.api_rich_ongoing`, `ui_rich_ongoing`, `opt_in_rich_ongoing` | TRUE | promoted ongoing: `FLAG_PROMOTED_ONGOING` set at enqueue when the app requested it, the notification is ongoing with a title (CallStyle: person name), standard/BigText/Call/Metric/Progress style, no custom views, not colorized, not a summary, channel above MIN and `POST_PROMOTED_NOTIFICATIONS` granted (`Host::has_permission`); `set_can_be_promoted` updates posted ones; promoted children are not cancelled with `REASON_CANCEL` of their summary. Needed from the shell: draw promoted notifications (status chip, "live" presentation); from the adapter: decode `EXTRA_REQUEST_PROMOTED_ONGOING` (`request_promoted_ongoing`), `EXTRA_COLORIZED` (`colorized_requested`), `MetricStyle`/`ProgressStyle` template; the permission backend for `POST_PROMOTED_NOTIFICATIONS` |
| `android.app.notification_update_shedding_allow_progress_completion` | TRUE | as implemented |
| `android.app.remove_remote_views` | false | custom views kept |
| `android.service.notification.notification_silent_flag` | TRUE | `FLAG_SILENT`, `fixSilentGroup` (group `"silent"` becomes the flag) |
| `com.android.server.notification.refactor_attention_helper` | TRUE | the attention logic ported is the `NotificationAttentionHelper` one |
| `com.android.server.notification.autogroup_summary_icon_update` | TRUE | aggregate summary icon/color/visibility/group alert from the children (`getAutobundledSummaryAttributes`), monochrome icon via `Host::autogroup_summary_icon` |
| `com.android.server.notification.random_conversation_ids` | TRUE | conversation channels get a unique opaque id (counter based, not a UUID), not `parent : conversation` |
| `android.app.notification_channel_vibration_effect_api` | TRUE | channel `VibrationEffect`s live in the channel parcelable owned by the adapter; the core stores/ranks the pattern only (see Deliberately different) |
| `android.app.hide_status_bar_notification` | TRUE | `HIDE_STATUS_BAR_NOTIFICATION` permission gating of the extras bit is the adapter's (the core cannot see inside the extras blob) |
| `android.app.nm_binder_perf_cache_channels` | TRUE | channel caching only; `getNotificationChannels` creating the package entry is reproduced |
| `android.app.no_sbnholder`, `ranking_update_ashmem`, `nm_summarization*`, `redact_sensitive_notifications_*`, `screenshare_notification_hiding`, `nm_classification_nls`, `callstyle_callback_api` | TRUE | transport / assistant / sensitive-content / call-event-listener features without a counterpart here (no notification assistant) |

`notification_minimalism`, `notification_lock_screen_settings` have no uses in `services/core/.../notification`.
Flags that `aconfig.py get` reports `NOT FOUND` are treated as false.

## Deliberately different

* **Synchronous pipeline**: Android's enqueue -> (200 ms assistant wait) -> post handler hops run inside the binder
  call (no assistant, FIFO handler). Group side effects Android posts to the handler (summary creation/removal,
  regrouping) run in `run_deferred` at the end of the same call; because they are decided before they run, a decision
  can be overtaken by an earlier queued one (the executor re-checks membership and re-creates or releases a summary
  that vanished). The "enqueued but not yet posted" list does not exist.
* One device user (user 0) but `userId` plumbing and `USER_ALL`/`USER_CURRENT` handling kept; no profiles,
  lockdown, work-profile redaction, `NotificationListenerFilter`, bubbles (only `can_bubble` from the channel setting +
  metadata), conversations (only conversation *channels* and `shortcut_id`; shortcuts are not validated), history database,
  bitmap offloading, usage-stats/metrics/statsd/event-log, instance ids, wake locks, notification assistants (NAS)
  and adjustments, `NotificationChannelLogger`, call-notification event listeners, critical (car) notifications
  (criticality is always NORMAL), the snooze-until-context assistant callbacks.
* **Forced grouping** is the real algorithm with these reductions: no bundle sections (no assistant), the canceled-summaries
  cache is not persisted; `config_autoGroupAtCount` = 2 (AOSP `config.xml`; the pre-forced-grouping classic value was 4;
  `Config::autogroup_at_count` overrides it). Aggregate summaries use the triggering section's first child channel; when an
  aggregate summary disappears for another reason than "no member left" (its channel was blocked/deleted) it is
  re-created at once if enough members remain, else they are released (Android leaves them orphaned). A removal looks up
  where a notification is *tracked* before where it would go now (Android uses the current section, which leaks entries
  when the channel changed section and the 3 s regroup has not run).
* **Ranking**: default `RankingMode::Sectioned` = media, foreground service, people/important conversation,
  importance, newest first, then the real Android 16 group proxy pass and `crtcl=..:intrsv=2:grnk=..:gsmry=..:sort:rnk=..`
  global sort keys (reproduced byte for byte, `gsk=""` < `gsk=x` < no sort key). `RankingMode::Time` is the plain Android
  16 order. Assistant overrides (people, snooze criteria, smart actions/replies, sentiment, summarization, proposed importance,
  classification) are always empty/neutral.
* **Alerts** are a decision (`Effect::Alert`), not playback: the shell/audio side plays it. Rules ported: importance >=
  DEFAULT, current user, update with `ONLY_ALERT_ONCE`, post silently (unsnooze, lifetime-extension re-post), listener
  hints, DND intercept, group alert suppression, `FLAG_SILENT`, 1 alert/s per package, polite cooldown (volume and mute),
  in-call (no vibration), insistent flag, lights. Not ported: ringer mode/volume/focus checks (the shell decides), the
  vibrate-while-unlocked setting, accessibility events/flash notifications, "work profile" cooldown setting.
* **Polite notifications**: per-channel state keyed `user:pkg:channel` (`user:pkg:` when "apply to all" and the user set
  no sound), avalanche keyed `user:cross_app_common_key`; the user settings come from `Host::setting`
  (`notification_cooldown_enabled`, `notification_cooldown_all`; defaults 1/1); the avalanche trigger is
  `on_avalanche_trigger` (wall clock). The last-alert time per channel is kept in the service, not in the channel.
* **Policy access** (`isNotificationPolicyAccessGranted`) is a stored package list plus `MANAGE_NOTIFICATIONS`.
* **Zen**: one global config: manual mode + policy; `AutomaticZenRule`s are stored/validated (name, 100 per package)
  but never evaluated, so they never change the mode; no `ZenPolicy` per rule, no device effects, no condition
  providers, no countdown. The repeat-caller list is kept in memory (recorded when a call notification ends,
  15 minutes), not persisted.
* **Snooze** keeps the full records in memory only (Android persists only keys/deadlines, which is useless without
  the records); 500 concurrent limit; group handling as `SnoozeNotificationRunnable`. A snoozed notification whose
  app updates it stays snoozed and shows the update on return.
* **Delegates**: single delegate per package (`setNotificationDelegate`), as `PreferencesHelper`.
* **Channel vibration effects** (`VibrationEffect` waveforms/composed effects of `notification_channel_vibration_effect_api`)
  are not decoded: `NotificationChannel.vibration_pattern` is the legacy pattern; the adapter keeps the channel
  parcelable and may forward its effect with the `Alert`.
* **Toast animation delays** (333 ms in, 250 ms out) are the AOSP numbers; the accessibility timeout scaling is not
  applied. Per-user toast visibility (`isUserVisible`) is not checked.
* Instant app detection, `isDefaultPhoneApp`, contacts lookups, ringer: all `Host` queries.

## UNVERIFIED

* `NotificationComparator.java` (the media/FGS/people/importance/time comparator) is **not in the sparse checkout** and
  Android 16 no longer uses it (SystemUI sections do the importance split); `RankingMode::Sectioned` reproduces the
  tiers named in the brief from memory of Android 9 to 15. If the real file shows up, only `ranking::sectioned_cmp`
  changes.
* `AudioAttributes.SUPPRESSIBLE_USAGES` (zen media/system categories): `media = UNKNOWN|MEDIA|GAME`, `system =
  ASSISTANCE_SONIFICATION` from memory (`AudioAttributes.java` is not in the checkout).
* `TOAST_WINDOW_TIMEOUT`/`TOAST_WINDOW_ANIM_BUFFER` (`PhoneWindowManager`) are not in the checkout: `LONG_DELAY = 3500`,
  `SHORT_DELAY = 2000` taken from the comments in `NotificationManagerService.java`; the 333/250 ms animation paddings are
  from the same file.
* `config_autoGroupAtCount` (2 in AOSP `config.xml`; the image's framework-res overlay value was not read).
* `PolitenessStrategy` parameters are the `SystemUiSystemPropertiesFlags` dev-flag defaults (T1 60 s, T2 10 s, volumes 30/0 %,
  counter 10, avalanche 120 s); a device config override would change them.
* The bundle-section / classification paths of `GroupHelper` were read but not ported (no assistant): any behaviour that
  depends on a classified notification is unverified here.
* `ZenModeConfig` default policy (alarms, media, calls and messages from starred contacts, repeat callers,
  conversations important, suppressed effects 157) is read from the constants in `ZenModeConfig.java`; the
  priority-channels-blocked bit is never set by default.
* `ValidateNotificationPeople` affinity values (0.5 contact, 1.0 starred) and the `STARRED` semantic for
  `PRIORITY_SENDERS_STARRED` are taken from `ZenModeFiltering.audienceMatches` + memory of the constants.
* Whether Android 16 still crashes the app for an FGS notification without small icon (`onNotificationError`): the code
  path in this checkout only logs ("ATTENTION: in a future release we will bail out"), which is what we do; the
  client-side `IllegalArgumentException` for a missing small icon is reproduced in the service since the adapter's
  client (framework.jar) normally throws it before the binder call.
* `handleIncomingUser` is reduced (see `handle_incoming_user`): messages for cross-user denials are close to AMS but not
  verbatim.

## Tests (`cargo test -p rbnotify`, 234 tests)

Recording fake host in `src/tests/fake.rs`. Scenarios per module:

* `enqueue` (55): new post/update/tags, null args, foreign package / unknown package / delegates (exact messages),
  missing small icon (new and legacy apps), missing channel + developer warning, reserved channels, pre-O default
  channel (importance from priority, demotion), POST_NOTIFICATIONS (modern/pre-33/explicit denial), blocked channel/group,
  media exemption, 50 per package, update rate shedding (and that new posts are not shed, progress completion passes),
  old `when`, immutable PendingIntent (remote input, bubble), CallStyle rule, full-screen-intent downgrade, instant
  apps, cross-user, FGS flag policies (strip, update-only, survive update, cannot be cancelled by app, protected while
  running, posted by AMS), media NO_DISMISS/NO_CLEAR, timeouts (default 3 days, FGS spared), cancel reasons, cancel all,
  delete intent on user dismissal only, click rules, shell permission checks, clear-all rules, package ban/removal/clear data,
  app active notifications, extras/blob/custom-view pass-through, style detection, progress helpers, conversation channel
  restore, listener packages exempt from quotas.
* `channels` (26): create defaults / app-forbidden fields, validation errors, same-app rule, rename/describe, raise vs
  downgrade importance and the user lock, locked field per change, missing/deleted update, delete + recreate undeletes,
  default/FGS/reserved channel deletion, blocking (cancel + broadcast), unlock, groups (block rules, rename, delete with
  channels, FGS preflight), pre-O default channel, default-channel-only permission sync, bypass-DND tracking and access,
  read permissions, badge/bubble prefs, text/vibration trimming, channel count limit, conversation channels, re-rank on change.
* `groups` (26): summary without group, group key formats, summary cancel cancels children (and spares FGS), summary
  updates (flag lost, group changed), clear-all; forced grouping: first alone / second creates the section summary with
  exact key, id, tag, flags, listener event order; alerting vs silent sections; threshold config (default 2); app groups
  with summary untouched; summary removed with the last child (`REASON_UNAUTOBUNDLED`); flag/icon/color/visibility
  inheritance incl. generic icon; summary not app-cancellable and counted for others' 50 limit; child regrouped by the
  app leaves; per package; clear all; silent forced-grouped children; summary-less app children aggregated after
  exactly 3 s (and back when the summary arrives); lonely summaries; sparse groups (6) with cached canceled summaries
  (re-post dropped, app cancel takes the former children); channel importance moves notifications between sections
  (3 s); conversations/media/calls not groupable; orphaned aggregate repair; legacy `silent` group.
* `flags` (11): lifetime extension (reply, prevented cancels re-posted to system UI only and once, every cancel path refused,
  click, user clear, action click + 200 ms + app update, flag not postable, clear data), promoted ongoing (all
  characteristics, permission, MIN channel, forged flag, user revoke, promoted child survives summary dismissal).
* `polite` (7): volume steps 1.0 -> 0.3 -> muted -> 0.3, quiet minute resets, per-app sharing vs user-set sound, user
  interaction reset, alarm exemption, settings off / not for non-conversations, avalanche (all apps, exemptions, 120 s end).
* `ranking` (13): recency, importance, media > FGS > people > importance, MIN not promoted, text change vs identical
  update, app `when`, global sort key format and sort-key order, group proxies and summary first, Time mode,
  ranking fields, per-listener visibility, deterministic ties.
* `listeners` (18): connect sync, unknown token, registration rules, enabled-list parsing, grant/revoke
  (bind/unbind/disconnect), updates only when changed, removal ranking, unregister, re-register, listener cancel
  rules, user scoping, shown/trim, history + archive bound, channel callbacks, death, suspension, status-bar icon pref.
* `snooze` (13), `toasts` (20), `zen` (18), `alerts` (13), `persist` (8: full round trip, header, unknown lines,
  dirty signalling, no dirtying on post, store failure), `random` (4: 300 seeded random sequences of ~150-1500
  operations with the invariants: unique keys, summary/autogroup consistency, sorted list, the shell's mirror built
  from callbacks equals the list, the last ranking sent equals the current one, every started life of every key ends
  with exactly one removal and a valid reason).
