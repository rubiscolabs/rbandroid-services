# Notification parcelables (Android 16 QPR2): `crates/rbabi-notif`

Hand written, bit exact to the Java `writeToParcel` / `CREATOR` of the framework (sources under `android/src/frameworks_base`,
file and method cited in the module docs). Four files are **not** in the sparse checkout and were fetched singly from
`android16-qpr2-release`: `graphics/java/.../drawable/Icon.java`, `graphics/java/.../Bitmap.java` (+ `Gainmap.java`),
`media/java/.../AudioAttributes.java`, `media/java/.../session/MediaSession.java` (Token), and `InstanceId.java`
(`frameworks/libs/modules-utils`). Release flags were read with `python3 -I tools/android/aconfig.py get android/rootfs <flag>`.

Principle: **nothing is dropped, nothing is guessed.** Every structure is parsed far enough to know its exact extent; whatever
the crate does not interpret is carried as a [`Region`](../../../crates/rbabi-notif/src/region.rs) (the bytes *and* the
binder / file descriptor objects inside them, copied with `Parcel::append_from`) and written back unchanged. Content that cannot
be parsed (unknown `RemoteViews` action tag, a span kind we cannot skip) is a typed `AbiError`, never a silent skip.
"Read then write == original bytes" is tested on golden and rich samples (`region::eq_modulo_objects` compares modulo the numbers
inside `flat_binder_object`s: a dup'd fd has another number).

## Flags consulted (all READ_ONLY in the image)

| flag | value | effect |
|---|---|---|
| `android.app.notification_channel_vibration_effect_api` | true | `NotificationChannel` ends with `int hasEffect [VibrationEffect]` |
| `android.app.lifetime_extension_refactor` | true | `NotificationStats` has the `smartReplied` byte |
| `android.appwidget.flags.draw_data_parcel` | true | `RemoteViews` action tag 35 (`SetDrawInstructionAction`) is read / written |
| `android.service.notification.notification_force_grouping` | true | `StatusBarNotification.groupKey()` = override group key |
| `android.service.notification.report_nls_start_and_end` | true | listener callbacks carry a `dispatchToken`; `onListenerConnected` gets an `IDispatchCompletionListener` |
| `android.app.hide_status_bar_notification` | true | `EXTRA_HIDE_STATUS_BAR_NOTIFICATION` kept only with `HIDE_STATUS_BAR_NOTIFICATION` |
| `android.app.nm_summarization`, `ui_rich_ongoing`, `api_rich_ongoing`, `android.service.notification.notification_classification` | true | no wire effect here |

## Types

| type | module | wire (summary) | decoded / carried |
|---|---|---|---|
| `CharSequence` | `text` | `int 1, String8` plain; `int 0, String8, {kind, body, start, end, flags}*, 0` spanned | all text; spans kept as (kind, exact body bytes, range, flags); kinds 1-21, 23-25, 27-29, 31 skippable, **22, 26, 30 refused** |
| `Bitmap`, `Gainmap` | `bitmap` | 3 ints, colorspace `byte[]`, w/h/rowBytes/density, 2 longs, blob (`0` inline `byte[]` / `1` ashmem: size, `ParcelFileDescriptor` non-null, comm 0, fd), `boolean hasGainmap [1, Gainmap]` | all header fields; pixels inline or the (dup'd) fd; never decoded to pixels |
| `Icon` | `icon` | type 1..6, payload (`Bitmap` / `String16 pkg, int resId, boolean mono, float inset` / `int len + blob` / `String16 uri`), tint `ColorStateList`, `BlendMode` int | fully decoded |
| `AudioAttributes`, `LocusId`, `ColorStateList`, `Person` | `media`, `person` | as Java | fully decoded; `VibrationEffect` extent only |
| `Bundle` (extras) | `extras` | `length, magic, N x (String16 key, writeValue)`, `mHasIntent` | lossless `Region` + entry index; typed getters (string, CharSequence(styled), int/long/bool, string/int/CharSequence arrays, nested bundles, `Bundle[]` messages, parcelable values and lists as (class, region)); `without_keys`, `with_value`, `ExtrasBuilder` rebuild in `ArrayMap` (hash) order |
| `Notification` | `notification` | see the module doc: 47 fields, no size prefix, trailing `ArraySet<PendingIntent>` | every field typed; `RemoteViews`, extras and bitmaps carried; nested `publicVersion` has its own trailing set |
| `Notification.Action`, `RemoteInput`, `BubbleMetadata` | `notification` | as Java | fully decoded |
| `RemoteViews` | `remoteviews` | mode, root caches (bitmaps, collection cache), `ApplicationInfo` typed object (squash marker + body), ideal size, ids, `N x (tag, action)`, flags, instance id, draw bool | modes, caches, `ReflectionAction` (all 19 value types), `BitmapReflection`, `SetOnClickResponse` / `OnCheckedChange`, `ViewGroupActionAdd` (recursive), `SetPendingIntentTemplate`, stylus response, resource / attribute / complex reflection, 12 int-only actions (padding, layout params, text size, tint, ...). **Carried raw** (extent parsed): `SetRemoteViewsAdapterIntent`, `TextViewDrawableAction`, `SetRemoteInputsAction`, `SetRippleDrawableColor`, `NightModeReflectionAction`, `SetRemoteCollectionItemListAdapterAction`, `SetDrawInstructionAction`, and the `ApplicationInfo` bytes (package name decoded). Tag 33 and unknown tags: error like Java |
| `NotificationChannel`, `NotificationChannelGroup` | `channel` | byte-flag fields; group embeds `writeParcelable(ParceledListSlice)` | fully decoded; `VibrationEffect` carried |
| `StatusBarNotification` | `sbn` | `String16 pkg, opPkg, int id, flag+tag, uid, pid, Notification, UserHandle, long postTime, flag+overrideGroupKey, flag+InstanceId` | decoded; `key()` / `group_key()` recomputed like Java |
| `Ranking`, `RankingMap`, `NotificationRankingUpdate` | `ranking` | `PARCEL_VERSION = 2`, 29 fields; the update is `writeParcelable(SharedMemory)` (class name + one fd) + `writeBundle(smartActions)`; the memory holds `writeParcelable(RankingMap)` | decoded; the update creates a sealed `memfd` and reads it with `pread`; `ShortcutInfo` refused (typed error) |
| `NotificationManager.Policy`, `AutomaticZenRule`, `Condition`, `ZenPolicy`, `ZenDeviceEffects`, `NotificationStats`, `SnoozeCriterion`, `ZenModeConfig`, `ZenModeConfig.ZenRule` (flag `modes_ui_tile_reactivates_last` = true: 3 extra instants), `AutomaticZenRule.AzrWithId`, `NotificationListenerFilter` (read) | `zen` | as Java | decoded |

`ParceledListSlice<T>` is `rbabi-intent`'s. Not covered: `ConversationChannelWrapper`, `Adjustment`, `NotificationHistory`,
`AttributionSource`, `ShortcutInfo`, `MediaSession.Token` (carried as an opaque parcelable in extras).

## Core conversion (`convert`)

`notification_to_data(&Notification, &mut impl HandleStore) -> rbnotify::NotificationData` fills the flat struct per
`docs/core/rbnotify.md`; icons and `PendingIntent`s are interned through the store (a `PendingIntent` handle is the identity of
its binder, `immutable` is asked of the activity manager once), the whole parcelable and the extras are stored under `BlobRef`s.
`apply_adjusted` writes back what `fixNotification` changed (flags, defaulted timeout, dropped full-screen intent, substituted
content intent, group / sort key). `strip_gated_extras` removes `EXTRA_MEDIA_REMOTE_*` (media styles, without
`MEDIA_CONTENT_CONTROL`), `EXTRA_SUBSTITUTE_APP_NAME`, `EXTRA_HIDE_STATUS_BAR_NOTIFICATION` (NotificationManagerService.java:9139-9215).

## Tests (`cargo test -p rbabi-notif`, 55)

Golden bytes derived from the source (minimal `Notification` word by word, `Bitmap` in place, `Icon`, `AudioAttributes`,
`ColorStateList`, `RemoteViews` root and reflection text action, `NotificationChannel`, `Action`, `RemoteInput` start, `StatusBarNotification`
tail), rich round trips (fds inside extras, nested public version, styled text, squashed `ApplicationInfo` back references,
landscape / portrait / sized modes), every 4-byte truncation of a rich notification is an error, 3000 seeded byte mutations never
panic, typed error cases (unknown action tag, nesting limit, bad span kind, wrong `Ranking` version, `ShortcutInfo`).
