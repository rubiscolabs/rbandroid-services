# aconfig (release flags) in the Android 16 image

Which `aconfig` flags are on in `android/rootfs` (Android 16 QPR2, build `BE4B.251210.005`), where the value comes
from, and how to ask. Tool: `tools/android/aconfig.py` (`python3 -I`, no dependencies), tests:
`python3 -I tools/android/aconfig_test.py`.

```
python3 -I tools/android/aconfig.py list  android/rootfs [REGEX]    flag  value  permission  source
python3 -I tools/android/aconfig.py get   android/rootfs pkg.name   every detail of one flag
python3 -I tools/android/aconfig.py check android/rootfs            decode everything, cross-check, counts
python3 -I tools/android/aconfig.py table android/rootfs REGEX...   markdown rows (this file's tables)
```

## Findings (read this first)

1. **Every flag in this image is READ_ONLY.** The release is built force-read-only: all 2905 flags of the 33
   `aconfig_flags.pb` files have `permission = 1` (READ_ONLY; `aconfig.proto`: `flag_permission { READ_ONLY = 1;
   READ_WRITE = 2 }`, `flag_state { ENABLED = 1; DISABLED = 2 }`), and every flag.info
   byte has the IsReadWrite bit clear (695 of them are `FixedReadOnlyBoolean`, the rest `ReadOnlyBoolean`). There are no
   read-write flags, no server override and no local override bit anywhere. So **no runtime state can change a value**:
   the release value is the value.
2. **pb and storage are the same set.** 2905 flags in the pb files, 2905 in the `flag.map` files, identical key sets, 0 value
   mismatches (`pb.state` vs `flag.val`), 0 permission mismatches (`pb.permission` vs `flag.info`), 0 flags in two containers.
   (The idea that RW flags are missing from the pb does not apply to this image: there are no RW flags. `pb.storage_backend`
   is NONE for all of them.)
3. **But ~730 flags that code uses are in neither.** The generated Java classes `FeatureFlagsImpl` (in `framework.jar` and the
   apex `javalib/*.jar`) are pure constants: every getter is `const/4 vA, #0|1; return vA`. Flags that evidently have no value in
   the release config are compiled in as constant **false** (679 of 733) and are not emitted into any pb nor any storage file.
   Example: `com.android.window.flags.always_seq_id_layout` is `false`, is in `framework.jar`
   (`FeatureFlagsImpl.alwaysSeqIdLayout()` returns the constant 0) and in no pb and no flag.map. `aconfig.py` therefore reads a
   third source, the constants of the `FeatureFlagsImpl` classes (a pure Python dex reader, no `dexdump`).
   For the 1910 flags that are both in a pb/storage and compiled in as a constant, the constant equals the storage value
   in 100% of cases (0 mismatches), so the three sources are consistent and `code` is as trustworthy as `storage`.
   (The 54 code-only `true` flags are the same flags under a renamed package: the mediaprovider/crashrecovery/sdksandbox jars
   say `android.provider.media.internal.flags`, `android.crashrecovery.internal.flags`, `android.app.sdksandbox.flags`, the pb
   declares them as `com.android.providers.media.flags`, `android.crashrecovery.flags`, `com.android.sdksandbox.flags`. Their
   real value is the pb one. The real code-only flags are the 679 `false` ones.)
4. **Limits.** Native code (C++/Rust flag headers compiled into SurfaceFlinger, libgui, libinput, inputflinger, installd, ...)
   has the same release values as pb/storage for flags that are in them (they come from the same build), but a flag that is in no
   pb is only visible to this tool through Java; for a native-only code-only flag assume `false` and check the `.so` if it matters.
   Runtime overrides that exist only on a booted device (`/metadata/aconfig/boot`, aconfigd server/local overrides,
   DeviceConfig/`device_config put`) are not in an extracted image; with no RW flags they can not apply to the pb/storage flags,
   but DeviceConfig reading getters (106 "non-constant" `FeatureFlagsImpl` getters, in stub copies of apex flags inside
   `framework.jar`) are not decided by this tool.
5. **Precedence used by `list/get/table`**: `storage:<container>` (flag.val; permission from flag.info) > `pb:<path>` (release
   `state`) > `code:<jar>` (compiled-in constant, permission READ_ONLY). A flag that is nowhere (not declared in the image) is
   `NOT FOUND`, and a flag that is only a non-constant DeviceConfig getter is also not listed.

## Counts (`aconfig.py check`)

| | |
|---|---|
| containers with storage files | 33: system (156 packages, 1823 flags), system_ext (16, 209), product (0, 0), vendor (1, 7), 29 apexes (2905 - 2039 = 866 flags) |
| flags in pb / in flag.map / in both | 2905 / 2905 / 2905 |
| storage-only / pb-only flags | 0 / 0 |
| pb vs storage value mismatches, permission mismatches | 0, 0 |
| flags with server/local override bits | 0 |
| compiled-in (`FeatureFlagsImpl`) flags with a recoverable name | 2749 (2643 constants, 106 non-constant stubs) |
| compiled-in constants that are also in pb/storage, and disagree | 1910, 0 |
| code-only flags (no pb, no flag.map) | 733: 679 false, 54 true (renamed-package aliases of pb flags, see 3) |
| effective values over all 3638 known flags | 2670 true, 968 false |

(apex symlink aliases `apex/com.android.x@VERSION` are not followed: they point at the same directory.)

## The named flags

| flag | value | RO/RW | container | from |
|---|---|---|---|---|
| `com.android.window.flags.always_seq_id_layout` | false | RO | system | code |
| `com.android.window.flags.always_seq_id_layout_wear` | false | RO | system | code |
| `com.android.window.flags.current_animator_scale_uses_shared_memory` | false | RO | system | code |
| `android.security.prevent_intent_redirect` | true | RO (fixed) | system | storage |
| `android.content.pm.relative_reference_intent_filters` | true | RO (fixed) | system | storage |
| `android.view.flags.toolkit_set_frame_rate_read_only` | true | RO (fixed) | system | storage |
| `android.media.tv.flags.apply_picture_profiles` | true | RO | system | storage |
| `com.android.graphics.libgui.flags.apply_picture_profiles` | true | RO (fixed) | system | storage |



## Storage file format (as decoded; AOSP `build/tools/aconfig/aconfig_storage_file`, android16-qpr2-release)

All files in the image are **version 2** (v1 and v3 are decoded too). Little endian; `str` = u32 length + bytes (no NUL).
Locations: `{system,system_ext,product,vendor}/etc/aconfig/{package.map,flag.map,flag.val,flag.info}` and
`apex/<name>/etc/{package.map,flag.map,flag.val,flag.info}`; each container's `aconfig_flags.pb` is one directory up
(`<partition>/etc/aconfig_flags.pb`, `apex/<name>/etc/aconfig_flags.pb`).

```
common prefix   u32 version | str container | u8 file_type (0 package.map, 1 flag.map, 2 flag.val, 3 flag.info) | u32 file_size (== real size)
package.map /   ... | u32 num_entries | u32 bucket_offset | u32 node_offset
 flag.map
flag.val /      ... | u32 num_flags | u32 data_offset (== header size)       then 1 byte per flag: 1 = true, 0 = false
 flag.info                                                                  flag.info byte: bit0 server override, bit1 READ_WRITE, bit2 local override

package.map     u32 buckets[T]  (T = first prime >= 2*num_packages from 7,17,29,53,97,193,389,769,1543,3079,6151,...;
                                 value = absolute file offset of the head node, 0 = empty)
                nodes: str package_name | u32 package_id | u64 fingerprint (v2+) | u8 redact_exported_reads (v3) |
                       u32 boolean_start_index | u32 next_offset (0 = end of chain)
flag.map        u32 buckets[T]  (T for num_flags)
                nodes: u32 package_id | str flag_name | u16 flag_type (0 ReadWriteBoolean, 1 ReadOnlyBoolean, 2 FixedReadOnlyBoolean)
                       | u16 flag_index (within the package) | u32 next_offset
value of flag   flag.val[ boolean_start_index(package) + flag_index ]  (the same index into flag.info)
hash            bucket = SipHash-1-3(key0 = key1 = 0, key bytes + 0xff) mod T      (sip_hasher13.rs; 0xff = Rust `str` hash terminator)
                package key: package name bytes;  flag key: "<package_id>/<flag_name>" (decimal id)
```

`flag_index` numbering is dense per package in flag-name order; chains are appended in node order. The writer in
`aconfig_test.py` reproduces every real file of the image byte for byte and the AOSP `test_utils.rs` "mockup" files (file
sizes 209/233/236 and 321, bucket arrays and chain offsets) from the same description, which pins the hash and the layouts.

pb (`aconfig_flags.pb`, `parsed_flags { repeated parsed_flag = 1 }`): `parsed_flag { 1 package, 2 name, 3 namespace,
4 description, 5 bug*, 6 state, 7 permission, 8 trace*, 9 is_fixed_read_only, 10 is_exported, 11 container,
12 metadata { 1 purpose, 2 storage backend } }`.

## Flags of the packages rbserver cares about

Generated with `aconfig.py table` (value = effective boot value; `from` = storage / pb / code, see above). All RO.
### `com.android.window.flags` (346 flags, 248 true)


| flag | value | RO/RW | container | from |
|---|---|---|---|---|
| `com.android.window.flags.activity_embedding_abort_cross_uid_launch_in_finishing_task_fragment` | true | RO | system | storage |
| `com.android.window.flags.activity_embedding_delay_task_fragment_finish_for_activity_launch` | true | RO | system | storage |
| `com.android.window.flags.activity_embedding_interactive_divider_flag` | true | RO | system | storage |
| `com.android.window.flags.activity_embedding_metrics` | false | RO | system | code |
| `com.android.window.flags.allow_disable_activity_record_input_sink` | true | RO (fixed) | system | storage |
| `com.android.window.flags.always_draw_magnification_fullscreen_border` | true | RO | system | storage |
| `com.android.window.flags.always_seq_id_layout` | false | RO | system | code |
| `com.android.window.flags.always_seq_id_layout_wear` | false | RO | system | code |
| `com.android.window.flags.always_update_wallpaper_permission` | true | RO | system | storage |
| `com.android.window.flags.aod_transition` | false | RO | system | code |
| `com.android.window.flags.app_compat_properties_api` | true | RO (fixed) | system | storage |
| `com.android.window.flags.app_compat_refactoring` | true | RO (fixed) | system | storage |
| `com.android.window.flags.app_compat_refactoring_fix_multiwindow_task_hierarchy` | true | RO | system | storage |
| `com.android.window.flags.app_compat_refactoring_force_change_for_letterbox_transitions` | false | RO | system | code |
| `com.android.window.flags.app_compat_refactoring_rounded_corners` | false | RO | system | code |
| `com.android.window.flags.app_compat_refactoring_rounded_corners_animation` | false | RO | system | code |
| `com.android.window.flags.app_compat_refactoring_set_appbounds_to_null_when_empty` | true | RO | system | storage |
| `com.android.window.flags.app_compat_refactoring_skip_starting_window_letterbox` | false | RO | system | code |
| `com.android.window.flags.app_compat_refactoring_use_activity_leash_for_letterboxing` | false | RO | system | code |
| `com.android.window.flags.app_compat_ui_framework` | false | RO | system | code |
| `com.android.window.flags.app_handle_no_relayout_on_exclusion_change` | true | RO | system | storage |
| `com.android.window.flags.apply_desk_activation_on_user_switch` | true | RO | system | storage |
| `com.android.window.flags.apply_lifecycle_on_pip_change` | false | RO | system | code |
| `com.android.window.flags.avoid_rebinding_intentionally_disconnected_wallpaper` | true | RO | system | storage |
| `com.android.window.flags.backup_and_restore_for_user_aspect_ratio_settings` | true | RO (fixed) | system | storage |
| `com.android.window.flags.bal_additional_start_modes` | true | RO | system | storage |
| `com.android.window.flags.bal_check_broadcast_when_dispatched` | true | RO | system | storage |
| `com.android.window.flags.bal_cover_intent_sender` | false | RO | system | code |
| `com.android.window.flags.bal_dont_bring_existing_background_task_stack_to_fg` | true | RO | system | storage |
| `com.android.window.flags.bal_reduce_grace_period` | false | RO | system | code |
| `com.android.window.flags.bal_report_aborted_activity_starts` | false | RO | system | code |
| `com.android.window.flags.bal_respect_app_switch_state_when_check_bound_by_foreground_uid` | true | RO | system | storage |
| `com.android.window.flags.bal_send_intent_with_options` | true | RO | system | storage |
| `com.android.window.flags.bal_strict_mode_ro` | true | RO (fixed) | system | storage |
| `com.android.window.flags.camera_compat_fullscreen_pick_same_task_activity` | true | RO | system | storage |
| `com.android.window.flags.camera_compat_landscape_camera_support` | false | RO | system | code |
| `com.android.window.flags.camera_compat_unify_camera_policies` | false | RO | system | code |
| `com.android.window.flags.clear_reusable_scvh_on_release` | true | RO | system | storage |
| `com.android.window.flags.close_fullscreen_and_splitscreen_keyboard_shortcut` | false | RO | system | code |
| `com.android.window.flags.close_task_keyboard_shortcut` | true | RO | system | storage |
| `com.android.window.flags.close_to_square_config_includes_status_bar` | false | RO | system | code |
| `com.android.window.flags.cover_display_opt_in` | true | RO (fixed) | system | storage |
| `com.android.window.flags.current_animator_scale_uses_shared_memory` | false | RO | system | code |
| `com.android.window.flags.default_desk_without_warmup_migration` | false | RO | system | code |
| `com.android.window.flags.defer_resume_focus_in_non_focused_window` | false | RO | system | code |
| `com.android.window.flags.density_390_api` | true | RO (fixed) | system | storage |
| `com.android.window.flags.deprecate_surface_animation_frame_callback` | false | RO | system | code |
| `com.android.window.flags.deprecate_window_animator_frame_callback` | false | RO | system | code |
| `com.android.window.flags.dimming_wallpaper_for_maximized_and_tiled` | false | RO | system | code |
| `com.android.window.flags.disable_desktop_launch_params_outside_desktop_bug_fix` | true | RO | system | storage |
| `com.android.window.flags.disable_non_resizable_app_snap_resizing` | true | RO | system | storage |
| `com.android.window.flags.disable_restore_non_fullscreen_bounds_on_configuration_change` | false | RO | system | code |
| `com.android.window.flags.do_not_force_wallpaper_for_freeform_task` | true | RO (fixed) | system | storage |
| `com.android.window.flags.enable_accessible_custom_headers` | true | RO | system | storage |
| `com.android.window.flags.enable_activity_embedding_support_for_connected_displays` | true | RO | system | storage |
| `com.android.window.flags.enable_app_handle_position_reporting` | true | RO | system | storage |
| `com.android.window.flags.enable_app_header_with_task_density` | true | RO | system | storage |
| `com.android.window.flags.enable_app_to_web_education_animation` | true | RO | system | storage |
| `com.android.window.flags.enable_auto_restart_on_display_move` | true | RO | system | storage |
| `com.android.window.flags.enable_backup_and_restore_display_window_settings` | true | RO (fixed) | system | storage |
| `com.android.window.flags.enable_block_non_desktop_display_window_drag_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_border_settings` | false | RO | system | code |
| `com.android.window.flags.enable_bounds_restoring_on_tiling_exit` | false | RO | system | code |
| `com.android.window.flags.enable_box_shadow_settings` | false | RO | system | code |
| `com.android.window.flags.enable_bug_fixes_for_secondary_display` | true | RO | system | storage |
| `com.android.window.flags.enable_camera_compat_compatibility_info_rotate_and_crop_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_camera_compat_external_display_rotation_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_camera_compat_for_desktop_windowing` | true | RO | system | storage |
| `com.android.window.flags.enable_camera_compat_for_desktop_windowing_opt_out` | true | RO | system | storage |
| `com.android.window.flags.enable_camera_compat_for_desktop_windowing_opt_out_api` | true | RO | system | storage |
| `com.android.window.flags.enable_camera_compat_sandbox_display_rotation_on_external_displays_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_camera_compat_track_task_and_app_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_caption_compat_inset_conversion` | false | RO | system | code |
| `com.android.window.flags.enable_caption_compat_inset_force_consumption` | true | RO | system | storage |
| `com.android.window.flags.enable_caption_compat_inset_force_consumption_always` | true | RO | system | storage |
| `com.android.window.flags.enable_cascading_windows` | true | RO | system | storage |
| `com.android.window.flags.enable_close_lid_interaction` | false | RO | system | code |
| `com.android.window.flags.enable_compat_ui_desktop_mode_synchronization_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_compat_ui_visibility_status` | true | RO | system | storage |
| `com.android.window.flags.enable_compatui_sysui_launcher_fix` | false | RO | system | code |
| `com.android.window.flags.enable_connected_displays_dnd` | true | RO | system | storage |
| `com.android.window.flags.enable_connected_displays_pip` | true | RO | system | storage |
| `com.android.window.flags.enable_connected_displays_wallpaper_presentations` | false | RO | system | code |
| `com.android.window.flags.enable_connected_displays_window_drag` | true | RO | system | storage |
| `com.android.window.flags.enable_crash_logging_for_desktop` | true | RO | system | storage |
| `com.android.window.flags.enable_cross_displays_app_launch_transition` | false | RO | system | code |
| `com.android.window.flags.enable_cross_displays_pip_task_launch` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_app_handle_animation` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_app_header_state_change_announcements` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_app_launch_alttab_transitions` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_app_launch_alttab_transitions_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_app_launch_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_app_launch_transitions` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_app_launch_transitions_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_close_shortcut_bugfix` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_close_task_animation_in_dtc_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_first_based_default_to_desktop_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_first_based_drag_to_maximize` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_first_fullscreen_refocus_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_first_listener` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_first_policy_in_lpm` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_first_top_fullscreen_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_ime_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_immersive_drag_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_indicator_in_separate_thread_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_invisible_task_removal_cleanup_bugfix` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_mode_through_dev_option` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_opening_deeplink_minimize_animation_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_recents_transitions_corners_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_splitscreen_transition_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_system_dialogs_transitions` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_tab_tearing_launch_animation` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_tab_tearing_minimize_animation_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_task_limit_separate_transition` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_taskbar_on_freeform_displays` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_trampoline_close_animation_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_wallpaper_activity_for_system_user` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_app_handle_education` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_windowing_app_to_web` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_app_to_web_education` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_app_to_web_education_integration` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_back_navigation` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_enter_transition_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_enter_transitions` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_windowing_enterprise_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_exit_by_minimize_transition_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_exit_transitions` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_windowing_exit_transitions_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_hsum` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_immersive_handle_hiding` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_modals_policy` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_mode` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_multi_instance_features` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_persistence` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_pip` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_pip_in_overview_bugfix` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_windowing_quick_switch` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_scvh_cache_bug_fix` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_size_constraints` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_task_limit` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_taskbar_running_apps` | true | RO | system | storage |
| `com.android.window.flags.enable_desktop_windowing_transitions` | false | RO | system | code |
| `com.android.window.flags.enable_desktop_windowing_wallpaper_activity` | true | RO | system | storage |
| `com.android.window.flags.enable_device_state_auto_rotate_setting_logging` | false | RO | system | code |
| `com.android.window.flags.enable_device_state_auto_rotate_setting_refactor` | true | RO | system | storage |
| `com.android.window.flags.enable_dialog_display_fixes` | true | RO | system | storage |
| `com.android.window.flags.enable_display_compat_mode` | true | RO | system | storage |
| `com.android.window.flags.enable_display_disconnect_interaction` | true | RO | system | storage |
| `com.android.window.flags.enable_display_focus_in_shell_transitions` | true | RO | system | storage |
| `com.android.window.flags.enable_display_reconnect_interaction` | true | RO | system | storage |
| `com.android.window.flags.enable_display_windowing_mode_switching` | true | RO | system | storage |
| `com.android.window.flags.enable_drag_end_stable_bounds_reset` | true | RO | system | storage |
| `com.android.window.flags.enable_drag_resize_set_up_in_bg_thread` | true | RO | system | storage |
| `com.android.window.flags.enable_drag_to_desktop_incoming_transitions_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_drag_to_maximize` | true | RO | system | storage |
| `com.android.window.flags.enable_dragging_pip_across_displays` | true | RO | system | storage |
| `com.android.window.flags.enable_drawing_app_handle` | true | RO | system | storage |
| `com.android.window.flags.enable_dream_activity_windowing_exclusion` | true | RO | system | storage |
| `com.android.window.flags.enable_dynamic_radius_computation_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_empty_desk_on_minimize` | true | RO | system | storage |
| `com.android.window.flags.enable_experimental_bubbles_controller` | false | RO | system | code |
| `com.android.window.flags.enable_external_display_persistence_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_freeform_box_shadows` | false | RO | system | code |
| `com.android.window.flags.enable_freeform_display_launch_params` | true | RO | system | storage |
| `com.android.window.flags.enable_full_screen_window_on_removing_split_screen_stage_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_fullscreen_window_controls` | false | RO | system | code |
| `com.android.window.flags.enable_fully_immersive_in_desktop` | true | RO | system | storage |
| `com.android.window.flags.enable_handle_input_fix` | true | RO | system | storage |
| `com.android.window.flags.enable_handlers_debugging_mode` | false | RO | system | code |
| `com.android.window.flags.enable_hold_to_drag_app_handle` | true | RO | system | storage |
| `com.android.window.flags.enable_independent_back_in_projected` | true | RO | system | storage |
| `com.android.window.flags.enable_inorder_transition_callbacks_for_desktop` | true | RO | system | storage |
| `com.android.window.flags.enable_input_layer_transition_fix` | true | RO | system | storage |
| `com.android.window.flags.enable_interaction_dependent_tab_tearing_bounds` | false | RO | system | code |
| `com.android.window.flags.enable_interactive_picture_in_picture` | false | RO | system | code |
| `com.android.window.flags.enable_key_gesture_handler_for_sysui` | true | RO | system | storage |
| `com.android.window.flags.enable_launcher_handle_go_home_keyboard_shortcut` | true | RO | system | storage |
| `com.android.window.flags.enable_minimize_button` | true | RO | system | storage |
| `com.android.window.flags.enable_mirror_display_no_activity` | true | RO | system | storage |
| `com.android.window.flags.enable_modals_fullscreen_with_permission` | true | RO | system | storage |
| `com.android.window.flags.enable_modals_fullscreen_with_platform_signature` | true | RO | system | storage |
| `com.android.window.flags.enable_move_to_next_display_shortcut` | true | RO | system | storage |
| `com.android.window.flags.enable_multi_display_home_focus_bug_fix` | false | RO | system | code |
| `com.android.window.flags.enable_multi_display_split` | false | RO | system | code |
| `com.android.window.flags.enable_multidisplay_trackpad_back_gesture` | true | RO | system | storage |
| `com.android.window.flags.enable_multiple_desktops_backend` | true | RO | system | storage |
| `com.android.window.flags.enable_multiple_desktops_default_activation_in_desktop_first_displays` | false | RO | system | code |
| `com.android.window.flags.enable_multiple_desktops_frontend` | true | RO | system | storage |
| `com.android.window.flags.enable_no_window_decoration_for_desks` | true | RO | system | storage |
| `com.android.window.flags.enable_non_default_display_split` | false | RO | system | code |
| `com.android.window.flags.enable_non_default_display_split_bugfix` | false | RO | system | code |
| `com.android.window.flags.enable_opaque_background_for_transparent_windows` | true | RO | system | storage |
| `com.android.window.flags.enable_overflow_button_for_taskbar_pinned_items` | false | RO | system | code |
| `com.android.window.flags.enable_per_display_desktop_wallpaper_activity` | true | RO | system | storage |
| `com.android.window.flags.enable_per_display_package_context_cache_in_statusbar_notif` | true | RO | system | storage |
| `com.android.window.flags.enable_per_display_window_decor_view_host_pool` | true | RO | system | storage |
| `com.android.window.flags.enable_persisting_display_size_for_connected_displays` | true | RO | system | storage |
| `com.android.window.flags.enable_pinning_app_with_context_menu` | true | RO | system | storage |
| `com.android.window.flags.enable_pip_params_update_notification_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_presentation_disallowed_on_unfocused_host_task` | true | RO | system | storage |
| `com.android.window.flags.enable_presentation_for_connected_displays` | false | RO | system | code |
| `com.android.window.flags.enable_projected_display_desktop_mode` | true | RO | system | storage |
| `com.android.window.flags.enable_quickswitch_desktop_split_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_reject_home_transition` | true | RO | system | storage |
| `com.android.window.flags.enable_remove_status_bar_input_layer` | true | RO | system | storage |
| `com.android.window.flags.enable_request_fullscreen_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_request_fullscreen_refactor` | false | RO | system | code |
| `com.android.window.flags.enable_request_fullscreen_restore_freeform_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_resizing_metrics` | true | RO | system | storage |
| `com.android.window.flags.enable_restart_menu_for_connected_displays` | true | RO | system | storage |
| `com.android.window.flags.enable_restore_to_previous_size_from_desktop_immersive` | true | RO | system | storage |
| `com.android.window.flags.enable_see_through_task_fragments` | true | RO | system | storage |
| `com.android.window.flags.enable_shell_initial_bounds_regression_bug_fix` | true | RO | system | storage |
| `com.android.window.flags.enable_shrink_window_bounds_after_drag` | true | RO | system | storage |
| `com.android.window.flags.enable_size_compat_mode_improvements_for_connected_displays` | true | RO | system | storage |
| `com.android.window.flags.enable_start_launch_transition_from_taskbar_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_sys_decors_callbacks_via_wm` | true | RO | system | storage |
| `com.android.window.flags.enable_tall_app_headers` | true | RO | system | storage |
| `com.android.window.flags.enable_task_resizing_keyboard_shortcuts` | true | RO | system | storage |
| `com.android.window.flags.enable_task_stack_observer_in_shell` | true | RO | system | storage |
| `com.android.window.flags.enable_taskbar_connected_displays` | false | RO | system | code |
| `com.android.window.flags.enable_taskbar_overflow` | true | RO | system | storage |
| `com.android.window.flags.enable_taskbar_recent_tasks_throttle_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_taskbar_recents_layout_transition` | true | RO | system | storage |
| `com.android.window.flags.enable_themed_app_headers` | true | RO | system | storage |
| `com.android.window.flags.enable_tile_resizing` | true | RO | system | storage |
| `com.android.window.flags.enable_top_visible_root_task_per_user_tracking` | true | RO (fixed) | system | storage |
| `com.android.window.flags.enable_transition_on_activity_set_requested_orientation` | true | RO | system | storage |
| `com.android.window.flags.enable_updated_display_connection_dialog` | true | RO | system | storage |
| `com.android.window.flags.enable_upscaling_size_compat_on_exiting_desktop_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_visual_indicator_in_transition_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_window_context_resources_update_on_config_change` | true | RO (fixed) | system | storage |
| `com.android.window.flags.enable_window_decoration_refactor` | false | RO | system | code |
| `com.android.window.flags.enable_window_drop_smooth_transition` | true | RO | system | storage |
| `com.android.window.flags.enable_window_repositioning_api` | false | RO | system | code |
| `com.android.window.flags.enable_windowing_dynamic_initial_bounds` | true | RO | system | storage |
| `com.android.window.flags.enable_windowing_edge_drag_resize` | true | RO | system | storage |
| `com.android.window.flags.enable_windowing_scaled_resizing` | true | RO | system | storage |
| `com.android.window.flags.enable_windowing_task_stack_order_bugfix` | true | RO | system | storage |
| `com.android.window.flags.enable_windowing_transition_handlers_observers` | true | RO | system | storage |
| `com.android.window.flags.enforce_edge_to_edge` | true | RO (fixed) | system | storage |
| `com.android.window.flags.ensure_keyguard_does_transition_starting_bug_fix` | false | RO | system | code |
| `com.android.window.flags.ensure_wallpaper_drawn_on_display_switch` | false | RO | system | code |
| `com.android.window.flags.enter_desktop_by_default_on_freeform_displays` | true | RO | system | storage |
| `com.android.window.flags.exclude_caption_from_app_bounds` | true | RO | system | storage |
| `com.android.window.flags.exclude_desk_roots_from_desktop_tasks` | true | RO | system | storage |
| `com.android.window.flags.excluding_layer_from_task_snapshot` | true | RO | system | storage |
| `com.android.window.flags.fallback_to_focused_display` | true | RO (fixed) | system | storage |
| `com.android.window.flags.fallback_transition_player` | false | RO | system | code |
| `com.android.window.flags.fifo_priority_for_major_ui_processes` | false | RO | system | code |
| `com.android.window.flags.fix_bal_reparent_existing_task` | true | RO | system | storage |
| `com.android.window.flags.fix_bubble_trampoline_animation` | false | RO | system | code |
| `com.android.window.flags.fix_hide_overlay_api` | true | RO (fixed) | system | storage |
| `com.android.window.flags.fix_leaking_visual_indicator` | true | RO | system | storage |
| `com.android.window.flags.fix_rapid_top_resumed_switch` | true | RO | system | storage |
| `com.android.window.flags.force_close_top_transparent_fullscreen_task` | true | RO | system | storage |
| `com.android.window.flags.form_factor_based_desktop_first_switch` | true | RO | system | storage |
| `com.android.window.flags.grant_manage_key_gestures_to_recents` | true | RO (fixed) | system | storage |
| `com.android.window.flags.handle_incompatible_tasks_in_desktop_launch_params` | true | RO | system | storage |
| `com.android.window.flags.ignore_aspect_ratio_restrictions_for_resizeable_freeform_activities` | true | RO | system | storage |
| `com.android.window.flags.ignore_corner_radius_and_shadows` | false | RO | system | code |
| `com.android.window.flags.ignore_current_params_in_desktop_launch_params` | true | RO | system | storage |
| `com.android.window.flags.ignore_override_task_bounds_if_incompatible_with_display` | true | RO | system | storage |
| `com.android.window.flags.ime_back_callback_leak_prevention` | false | RO | system | code |
| `com.android.window.flags.include_top_transparent_fullscreen_task_in_desktop_heuristic` | true | RO | system | storage |
| `com.android.window.flags.inherit_task_bounds_for_trampoline_task_launches` | true | RO | system | storage |
| `com.android.window.flags.jank_api` | true | RO (fixed) | system | storage |
| `com.android.window.flags.keyboard_shortcuts_to_switch_desks` | true | RO | system | storage |
| `com.android.window.flags.keyguard_remove_default_display_usage` | true | RO | system | storage |
| `com.android.window.flags.letterbox_background_wallpaper` | false | RO | system | code |
| `com.android.window.flags.limit_system_fullscreen_override_to_default_display` | true | RO | system | storage |
| `com.android.window.flags.migrate_basic_legacy_ready` | false | RO | system | code |
| `com.android.window.flags.move_to_external_display_shortcut` | false | RO | system | code |
| `com.android.window.flags.move_to_next_display_shortcut_with_projected_mode` | true | RO | system | storage |
| `com.android.window.flags.multi_crop` | true | RO | system | storage |
| `com.android.window.flags.multiple_system_navigation_observer_callbacks` | true | RO | system | storage |
| `com.android.window.flags.nested_tasks_with_independent_bounds_bugfix` | true | RO | system | storage |
| `com.android.window.flags.no_alpha_rotation_enter_animation` | false | RO | system | code |
| `com.android.window.flags.opt_out_override_orientation_to_user` | false | RO | system | code |
| `com.android.window.flags.parallel_cd_transitions_during_recents` | true | RO | system | storage |
| `com.android.window.flags.polish_close_wallpaper_includes_open_change` | false | RO | system | code |
| `com.android.window.flags.port_window_size_animation` | false | RO | system | code |
| `com.android.window.flags.predictive_back_callback_cancellation_fix` | true | RO | system | storage |
| `com.android.window.flags.predictive_back_delay_wm_transition` | true | RO | system | storage |
| `com.android.window.flags.predictive_back_intercept_transition` | true | RO | system | storage |
| `com.android.window.flags.predictive_back_priority_system_navigation_observer` | true | RO (fixed) | system | storage |
| `com.android.window.flags.predictive_back_stop_keycode_back_forwarding` | false | RO | system | code |
| `com.android.window.flags.predictive_back_swipe_edge_none_api` | true | RO (fixed) | system | storage |
| `com.android.window.flags.predictive_back_system_override_callback` | true | RO (fixed) | system | storage |
| `com.android.window.flags.predictive_back_timestamp_api` | true | RO (fixed) | system | storage |
| `com.android.window.flags.preserve_recents_task_configuration_on_relaunch` | true | RO | system | storage |
| `com.android.window.flags.rear_display_disable_force_desktop_system_decorations` | true | RO (fixed) | system | storage |
| `com.android.window.flags.reduce_changed_exclusion_rects_msgs` | true | RO (fixed) | system | storage |
| `com.android.window.flags.reduce_task_snapshot_memory_usage` | true | RO (fixed) | system | storage |
| `com.android.window.flags.reenable_app_handle_animations` | true | RO | system | storage |
| `com.android.window.flags.reenable_app_handle_color_animations` | false | RO | system | code |
| `com.android.window.flags.refactor_match_parent_bounds` | false | RO | system | code |
| `com.android.window.flags.relative_insets` | true | RO (fixed) | system | storage |
| `com.android.window.flags.release_all_transition_surfaces` | false | RO | system | code |
| `com.android.window.flags.remove_desk_on_last_task_removal` | true | RO | system | storage |
| `com.android.window.flags.remove_get_dimmer` | false | RO | system | code |
| `com.android.window.flags.reparent_window_token_api` | true | RO (fixed) | system | storage |
| `com.android.window.flags.repository_based_persistence` | true | RO | system | storage |
| `com.android.window.flags.repository_based_persistence_bg_thread` | false | RO | system | code |
| `com.android.window.flags.respect_fullscreen_activity_option_in_desktop_launch_params` | true | RO | system | storage |
| `com.android.window.flags.respect_orientation_change_for_unresizeable` | true | RO | system | storage |
| `com.android.window.flags.respect_requested_task_snapshot_resolution` | false | RO | system | code |
| `com.android.window.flags.restore_user_aspect_ratio_settings_using_service` | true | RO (fixed) | system | storage |
| `com.android.window.flags.restrict_freeform_hidden_system_bars_to_filling_tasks` | true | RO | system | storage |
| `com.android.window.flags.return_all_visible_activities_for_vis` | true | RO (fixed) | system | storage |
| `com.android.window.flags.root_task_for_bubble` | false | RO | system | code |
| `com.android.window.flags.safe_region_letterboxing_v1` | true | RO | system | storage |
| `com.android.window.flags.screen_recording_callbacks` | true | RO (fixed) | system | storage |
| `com.android.window.flags.scrolling_from_letterbox` | false | RO | system | code |
| `com.android.window.flags.scvh_set_focusable` | false | RO | system | code |
| `com.android.window.flags.scvh_surface_control_lifetime_fix` | true | RO (fixed) | system | storage |
| `com.android.window.flags.sdk_desired_present_time` | true | RO (fixed) | system | storage |
| `com.android.window.flags.set_sc_properties_in_client` | true | RO (fixed) | system | storage |
| `com.android.window.flags.show_app_handle_large_screens` | false | RO | system | code |
| `com.android.window.flags.show_biometric_prompt_secondary_display_message` | true | RO | system | storage |
| `com.android.window.flags.show_desktop_experience_dev_option` | true | RO | system | storage |
| `com.android.window.flags.show_desktop_windowing_dev_option` | true | RO | system | storage |
| `com.android.window.flags.show_home_behind_desktop` | false | RO | system | code |
| `com.android.window.flags.skip_compat_ui_education_in_desktop_mode` | true | RO | system | storage |
| `com.android.window.flags.skip_deactivation_of_desk_with_nothing_in_front` | true | RO | system | storage |
| `com.android.window.flags.skip_decor_view_relayout_when_closing_bugfix` | true | RO | system | storage |
| `com.android.window.flags.support_gemini_on_multi_display` | true | RO (fixed) | system | storage |
| `com.android.window.flags.system_content_priority` | false | RO | system | code |
| `com.android.window.flags.system_ui_post_animation_end` | true | RO | system | storage |
| `com.android.window.flags.task_fragment_companion_activity` | true | RO (fixed) | system | storage |
| `com.android.window.flags.taskbar_running_tasks_in_splitscreen_select` | true | RO | system | storage |
| `com.android.window.flags.toggle_fullscreen_state_via_fullscreen_key` | true | RO | system | storage |
| `com.android.window.flags.touch_pass_through_opt_in` | true | RO | system | storage |
| `com.android.window.flags.transfer_starting_window_to_next_when_invisible` | false | RO | system | code |
| `com.android.window.flags.transit_ready_tracking` | false | RO | system | code |
| `com.android.window.flags.transit_tracker_plumbing` | false | RO | system | code |
| `com.android.window.flags.transition_handler_cuj_tags` | false | RO | system | code |
| `com.android.window.flags.unify_shell_binders` | false | RO | system | code |
| `com.android.window.flags.universal_resizable_by_default` | true | RO | system | storage |
| `com.android.window.flags.untrusted_embedding_any_app_permission` | false | RO | system | code |
| `com.android.window.flags.untrusted_embedding_state_sharing` | true | RO (fixed) | system | storage |
| `com.android.window.flags.update_dims_when_window_shown` | false | RO | system | code |
| `com.android.window.flags.update_task_crop_in_sync` | true | RO | system | storage |
| `com.android.window.flags.use_input_reported_focus_for_accessibility` | false | RO | system | code |
| `com.android.window.flags.vdm_force_app_universal_resizable_api` | true | RO | system | storage |
| `com.android.window.flags.wait_for_present_fence_on_display_switch` | false | RO | system | code |

### `android.view.flags` (38 flags, 25 true)


| flag | value | RO/RW | container | from |
|---|---|---|---|---|
| `android.view.flags.buffer_stuffing_multi_recovery` | false | RO | system | code |
| `android.view.flags.buffer_stuffing_recovery` | true | RO (fixed) | system | storage |
| `android.view.flags.customizable_window_headers` | true | RO (fixed) | system | storage |
| `android.view.flags.deprecate_surface_view_z_order_apis` | false | RO | system | code |
| `android.view.flags.disable_draw_wake_lock` | true | RO (fixed) | system | storage |
| `android.view.flags.dynamic_view_rotary_haptics_configuration` | true | RO | system | storage |
| `android.view.flags.enable_arrow_icon_on_hover_when_clickable` | true | RO | system | storage |
| `android.view.flags.enable_dispatch_on_scroll_changed` | true | RO | system | storage |
| `android.view.flags.enable_invalidate_check_thread` | false | RO | system | code |
| `android.view.flags.enable_scroll_feedback_for_touch` | true | RO (fixed) | system | storage |
| `android.view.flags.enable_surface_native_alloc_registration_ro` | true | RO (fixed) | system | storage |
| `android.view.flags.enable_use_measure_cache_during_force_layout` | false | RO | system | code |
| `android.view.flags.enable_vector_cursor_a11y_settings` | true | RO (fixed) | system | storage |
| `android.view.flags.enable_vector_cursors` | true | RO (fixed) | system | storage |
| `android.view.flags.expected_presentation_time_api` | false | RO | system | code |
| `android.view.flags.expected_presentation_time_read_only` | false | RO | system | code |
| `android.view.flags.notify_gpu_load_up` | true | RO | system | storage |
| `android.view.flags.root_view_changed_listener` | true | RO | system | storage |
| `android.view.flags.scroll_capture_relax_scroll_view_criteria` | true | RO | system | storage |
| `android.view.flags.scroll_capture_target_z_order_fix` | true | RO | system | storage |
| `android.view.flags.scroll_feedback_api` | true | RO | system | storage |
| `android.view.flags.sensitive_content_app_protection` | true | RO (fixed) | system | storage |
| `android.view.flags.sensitive_content_app_protection_api` | true | RO | system | storage |
| `android.view.flags.sensitive_content_premature_protection_removed_fix` | true | RO (fixed) | system | storage |
| `android.view.flags.set_frame_rate_callback` | false | RO | system | code |
| `android.view.flags.surface_view_get_surface_package` | true | RO (fixed) | system | storage |
| `android.view.flags.surface_view_set_composition_order` | true | RO (fixed) | system | storage |
| `android.view.flags.toolkit_frame_rate_by_size_read_only` | false | RO | system | code |
| `android.view.flags.toolkit_frame_rate_debug` | false | RO | system | code |
| `android.view.flags.toolkit_frame_rate_touch_boost_25q1` | false | RO | system | code |
| `android.view.flags.toolkit_initial_touch_boost` | false | RO | system | code |
| `android.view.flags.toolkit_metrics_for_frame_rate_decision` | false | RO | system | code |
| `android.view.flags.toolkit_set_frame_rate` | false | RO | system | code |
| `android.view.flags.toolkit_set_frame_rate_read_only` | true | RO (fixed) | system | storage |
| `android.view.flags.toolkit_viewgroup_set_requested_frame_rate_api` | true | RO (fixed) | system | storage |
| `android.view.flags.use_refactored_round_scrollbar` | true | RO (fixed) | system | storage |
| `android.view.flags.use_view_based_rotary_encoder_scroll_haptics` | true | RO | system | storage |
| `android.view.flags.view_velocity_api` | true | RO | system | storage |

### `android.app` (89 flags, 66 true)


| flag | value | RO/RW | container | from |
|---|---|---|---|---|
| `android.app.always_rebind_user_set_wallpaper` | false | RO | system | code |
| `android.app.api_metric_style` | false | RO | system | code |
| `android.app.api_rich_ongoing` | true | RO | system | storage |
| `android.app.api_rich_ongoing_permission` | true | RO | system | storage |
| `android.app.api_tvextender` | true | RO (fixed) | system | storage |
| `android.app.app_exit_info_debug_memory_api` | false | RO | system | code |
| `android.app.app_restrictions_api` | true | RO | system | storage |
| `android.app.app_start_info` | true | RO | system | storage |
| `android.app.app_start_info_component` | true | RO | system | storage |
| `android.app.background_install_control_callback_api` | true | RO | system | storage |
| `android.app.backup_restore_logging` | false | RO | system | code |
| `android.app.bic_client` | true | RO (fixed) | system | storage |
| `android.app.category_voicemail` | true | RO | system | storage |
| `android.app.clean_up_spans_and_new_lines` | true | RO | system | storage |
| `android.app.compact_heads_up_notification_reply` | false | RO | system | code |
| `android.app.device_unlock_listener` | true | RO | system | storage |
| `android.app.early_render_thread_priority_boost` | true | RO | system | storage |
| `android.app.enable_connected_displays_wallpaper` | true | RO | system | storage |
| `android.app.enable_current_mode_type_binder_cache` | true | RO (fixed) | system | storage |
| `android.app.enable_night_mode_binder_cache` | true | RO | system | storage |
| `android.app.enable_pip_ui_state_callback_on_entering` | true | RO | system | storage |
| `android.app.enable_process_observer_broadcast_on_process_started` | true | RO | system | storage |
| `android.app.enable_tv_implicit_enter_pip_restriction` | true | RO | system | storage |
| `android.app.enable_wallpaper_transform_surface_control_command` | true | RO | system | storage |
| `android.app.enforce_pic_testmode_protocol` | true | RO (fixed) | system | storage |
| `android.app.evenly_divided_call_style_action_layout` | true | RO | system | storage |
| `android.app.fix_contrast_and_force_invert_state_for_multi_user` | true | RO | system | storage |
| `android.app.fix_wallpaper_crops_on_restore` | true | RO | system | storage |
| `android.app.get_binding_uid_importance` | true | RO | system | storage |
| `android.app.get_free_memory` | false | RO | system | code |
| `android.app.get_optimization_info_from_app_process` | true | RO | system | storage |
| `android.app.hide_status_bar_notification` | true | RO | system | storage |
| `android.app.include_anr_subreason` | true | RO | system | storage |
| `android.app.introduce_new_service_ontimeout_callback` | true | RO | system | storage |
| `android.app.jank_perceptible_narrow` | true | RO | system | storage |
| `android.app.jank_perceptible_narrow_holdback` | false | RO | system | code |
| `android.app.lifetime_extension_refactor` | true | RO | system | storage |
| `android.app.live_wallpaper_content_handling` | true | RO | system | storage |
| `android.app.metric_style_unit_in_label` | false | RO | system | code |
| `android.app.modes_api` | true | RO | system | storage |
| `android.app.modes_ui` | true | RO | system | storage |
| `android.app.modes_ui_dnd_slice` | true | RO | system | storage |
| `android.app.modes_ui_dnd_tile` | false | RO | system | code |
| `android.app.modes_ui_tile_reactivates_last` | true | RO | system | storage |
| `android.app.nm_binder_perf_cache_channels` | true | RO | system | storage |
| `android.app.nm_binder_perf_get_apps_with_channels` | true | RO | system | storage |
| `android.app.nm_binder_perf_permission_check` | true | RO | system | storage |
| `android.app.nm_binder_perf_throttle_notify` | true | RO | system | storage |
| `android.app.nm_collapsed_lines` | false | RO | system | code |
| `android.app.nm_contextual_display` | false | RO | system | code |
| `android.app.nm_highlights` | false | RO | system | code |
| `android.app.nm_insights` | false | RO | system | code |
| `android.app.nm_summarization` | true | RO | system | storage |
| `android.app.nm_summarization_all` | false | RO | system | code |
| `android.app.nm_summarization_onboarding_ui` | true | RO | system | storage |
| `android.app.nm_summarization_ui` | true | RO | system | storage |
| `android.app.no_sbnholder` | true | RO | system | storage |
| `android.app.notification_channel_vibration_effect_api` | true | RO | system | storage |
| `android.app.notification_classification_ui` | true | RO | system | storage |
| `android.app.notification_expansion_optional` | false | RO | system | code |
| `android.app.notification_is_animated_action_api` | false | RO | system | code |
| `android.app.notification_no_custom_view_conversations` | true | RO | system | storage |
| `android.app.notification_top_line_margin_fix` | true | RO | system | storage |
| `android.app.notification_update_shedding_allow_progress_completion` | true | RO | system | storage |
| `android.app.notifications_redesign_app_icons` | true | RO | system | storage |
| `android.app.notifications_redesign_fonts` | true | RO (fixed) | system | storage |
| `android.app.notifications_redesign_templates` | true | RO | system | storage |
| `android.app.notifications_redesign_themed_app_icons` | false | RO | system | code |
| `android.app.notify_keyguard_events` | true | RO | system | storage |
| `android.app.on_restart_activity_lifecycle_callback` | false | RO | system | code |
| `android.app.opt_in_rich_ongoing` | true | RO | system | storage |
| `android.app.pic_test_mode` | true | RO | system | storage |
| `android.app.pinner_service_client_api` | true | RO | system | storage |
| `android.app.remove_remote_views` | false | RO | system | code |
| `android.app.report_postgc_memory_metrics` | true | RO | system | storage |
| `android.app.restrict_audio_attributes_alarm` | true | RO | system | storage |
| `android.app.restrict_audio_attributes_call` | true | RO | system | storage |
| `android.app.restrict_audio_attributes_media` | true | RO | system | storage |
| `android.app.sdk_context_in_app_process` | false | RO | system | code |
| `android.app.sharedpreferences_skip_fsync` | false | RO | system | code |
| `android.app.skip_bg_mem_trim_on_fg_app` | false | RO | system | code |
| `android.app.skip_ref_content_provider` | true | RO (fixed) | system | storage |
| `android.app.system_dialer_phone_call_fgs_grant` | false | RO | system | code |
| `android.app.system_terms_of_address_enabled` | true | RO | system | storage |
| `android.app.ui_rich_ongoing` | true | RO | system | storage |
| `android.app.uid_importance_listener_for_uids` | true | RO | system | storage |
| `android.app.update_recents_from_system` | true | RO | system | storage |
| `android.app.use_app_info_not_launched` | true | RO (fixed) | system | storage |
| `android.app.use_sticky_bcast_cache` | true | RO (fixed) | system | storage |

### `android.content.pm` (41 flags, 35 true)


| flag | value | RO/RW | container | from |
|---|---|---|---|---|
| `android.content.pm.alternative_for_dexopt_cleanup` | true | RO (fixed) | system | storage |
| `android.content.pm.always_load_past_certs_v4` | true | RO (fixed) | system | storage |
| `android.content.pm.app_compat_option_16kb` | true | RO (fixed) | system | storage |
| `android.content.pm.app_compat_warnings_16kb` | true | RO (fixed) | system | storage |
| `android.content.pm.archiving` | true | RO | system | storage |
| `android.content.pm.asl_in_apk_app_metadata_source` | true | RO (fixed) | system | storage |
| `android.content.pm.audio_playback_capture_allowance` | false | RO | system | code |
| `android.content.pm.cache_query_intent_activities_in_client_side` | false | RO | system | code |
| `android.content.pm.change_launcher_badging` | false | RO | system | code |
| `android.content.pm.cloud_compilation_pm` | true | RO (fixed) | system | storage |
| `android.content.pm.consolidate_package_changed_broadcasts` | true | RO | system | storage |
| `android.content.pm.disallow_sdk_libs_to_be_apps` | false | RO | system | code |
| `android.content.pm.emergency_install_permission` | true | RO | system | storage |
| `android.content.pm.fix_duplicated_flags` | true | RO | system | storage |
| `android.content.pm.get_package_info` | true | RO | system | storage |
| `android.content.pm.get_package_info_with_fd` | true | RO | system | storage |
| `android.content.pm.get_package_storage_stats` | true | RO (fixed) | system | storage |
| `android.content.pm.get_resolved_apk_path` | true | RO | system | storage |
| `android.content.pm.improve_install_freeze` | true | RO | system | storage |
| `android.content.pm.include_broadcast_debug_reason` | true | RO | system | storage |
| `android.content.pm.include_feature_flags_in_package_cacher` | true | RO (fixed) | system | storage |
| `android.content.pm.introduce_media_processing_type` | true | RO | system | storage |
| `android.content.pm.merge_package_changed_broadcast` | true | RO (fixed) | system | storage |
| `android.content.pm.min_target_sdk_24` | true | RO (fixed) | system | storage |
| `android.content.pm.protect_supervision_packages` | true | RO | system | storage |
| `android.content.pm.provide_info_of_apk_in_apex` | true | RO (fixed) | system | storage |
| `android.content.pm.quarantined_enabled` | false | RO | system | code |
| `android.content.pm.read_install_info` | true | RO | system | storage |
| `android.content.pm.recoverability_detection` | true | RO (fixed) | system | storage |
| `android.content.pm.relative_reference_intent_filters` | true | RO (fixed) | system | storage |
| `android.content.pm.remove_hidden_module_usage` | true | RO | system | storage |
| `android.content.pm.restrict_nonpreloads_system_shareduids` | true | RO (fixed) | system | storage |
| `android.content.pm.rollback_lifetime` | true | RO (fixed) | system | storage |
| `android.content.pm.sdk_dependency_installer` | true | RO | system | storage |
| `android.content.pm.sdk_lib_independence` | false | RO | system | code |
| `android.content.pm.set_pre_verified_domains` | true | RO | system | storage |
| `android.content.pm.stay_stopped` | true | RO | system | storage |
| `android.content.pm.uid_based_provider_lookup` | true | RO | system | storage |
| `android.content.pm.use_art_service_v2` | true | RO | system | storage |
| `android.content.pm.use_pia_v2` | true | RO | system | storage |
| `android.content.pm.verification_service` | true | RO (fixed) | system | storage |

### `android.os` (64 flags, 37 true)


| flag | value | RO/RW | container | from |
|---|---|---|---|---|
| `android.os.adpf_25q2_metrics` | false | RO | system | code |
| `android.os.adpf_cap_max_batch_size` | false | RO | system | code |
| `android.os.adpf_gpu_report_actual_work_duration` | true | RO | system | storage |
| `android.os.adpf_graphics_pipeline` | false | RO | system | code |
| `android.os.adpf_hwui_gpu` | false | RO | system | code |
| `android.os.adpf_measure_during_input_event_boost` | true | RO | system | storage |
| `android.os.adpf_obtainview_boost` | false | RO | system | code |
| `android.os.adpf_platform_power_efficiency` | false | RO | system | code |
| `android.os.adpf_prefer_power_efficiency` | true | RO | system | storage |
| `android.os.adpf_use_fmq_channel` | true | RO | system | storage |
| `android.os.adpf_use_fmq_channel_fixed` | true | RO (fixed) | system | storage |
| `android.os.adpf_use_load_hints` | true | RO (fixed) | system | storage |
| `android.os.allow_consentless_bugreport_delegated_consent` | true | RO | system | storage |
| `android.os.allow_private_profile` | true | RO | system | storage |
| `android.os.allow_thermal_hal_skin_forecast` | false | RO | system | code |
| `android.os.allow_thermal_headroom_thresholds` | true | RO | system | storage |
| `android.os.allow_thermal_thresholds_callback` | true | RO | system | storage |
| `android.os.android_os_build_vanilla_ice_cream` | false | RO | system | code |
| `android.os.api_for_backported_fixes` | true | RO | system | storage |
| `android.os.async_trace_for_track` | false | RO | system | code |
| `android.os.battery_part_status_api` | true | RO (fixed) | system | storage |
| `android.os.battery_saver_supported_check_api` | false | RO | system | code |
| `android.os.battery_service_support_current_adb_command` | true | RO (fixed) | system | storage |
| `android.os.binder_cache_transaction_trace_names` | true | RO | system | storage |
| `android.os.binder_frozen_state_change_callback` | true | RO | system | storage |
| `android.os.bluetooth_bugreport_mode` | true | RO | system | storage |
| `android.os.bugreport_deferred_consent_screenshot_fix` | true | RO | system | storage |
| `android.os.bugreport_multi_display_screenshot_enabled` | false | RO | system | code |
| `android.os.count_class_instances_api` | true | RO | system | storage |
| `android.os.cpu_gpu_headrooms` | true | RO | system | storage |
| `android.os.disable_madvise_artfile_default` | true | RO | system | storage |
| `android.os.enable_angle_deny_list` | false | RO | system | code |
| `android.os.enable_angle_for_games` | false | RO | system | code |
| `android.os.enable_has_binders` | false | RO | system | code |
| `android.os.enforce_strict_file_mode_check` | false | RO | system | code |
| `android.os.get_private_space_settings` | true | RO | system | storage |
| `android.os.ipc_data_cache_module_adservices` | true | RO (fixed) | system | storage |
| `android.os.ipc_data_cache_testmode_apis` | true | RO (fixed) | system | storage |
| `android.os.low_light_dream_behavior` | true | RO | system | storage |
| `android.os.mainline_vcn_platform_api` | true | RO | system | storage |
| `android.os.material_colors_10_2024` | false | RO | system | code |
| `android.os.material_colors_2025_03` | false | RO | system | code |
| `android.os.material_default_user_icon` | false | RO | system | code |
| `android.os.material_motion_tokens` | true | RO | system | storage |
| `android.os.material_shape_tokens` | true | RO | system | storage |
| `android.os.message_queue_testability` | true | RO (fixed) | system | storage |
| `android.os.native_framework_prototype` | false | RO | system | code |
| `android.os.native_looper_skip_epoll_wait_for_zero_timeout` | false | RO | system | code |
| `android.os.network_time_uses_shared_memory` | true | RO | system | storage |
| `android.os.ordered_broadcast_multiple_permissions` | false | RO | system | code |
| `android.os.parcel_marshall_bytebuffer` | true | RO (fixed) | system | storage |
| `android.os.parcel_string_cache_enabled` | false | RO | system | code |
| `android.os.perfetto_sdk_tracing` | true | RO | system | storage |
| `android.os.perfetto_sdk_tracing_v2` | true | RO | system | storage |
| `android.os.perfetto_sdk_tracing_v3` | false | RO | system | code |
| `android.os.remove_app_profiler_pss_collection` | true | RO | system | storage |
| `android.os.security_state_service` | true | RO | system | storage |
| `android.os.state_of_health_public` | false | RO | system | code |
| `android.os.storage_lifetime_api` | true | RO (fixed) | system | storage |
| `android.os.strict_mode_restricted_network` | false | RO | system | code |
| `android.os.telemetry_apis_framework_initialization` | true | RO (fixed) | system | storage |
| `android.os.update_engine_api` | true | RO (fixed) | system | storage |
| `android.os.use_concurrent_message_queue_in_apps` | false | RO | system | code |
| `android.os.use_query_angle_choice` | false | RO | system | code |

### `android.security` (55 flags, 29 true)


| flag | value | RO/RW | container | from |
|---|---|---|---|---|
| `android.security.aapm_api` | true | RO (fixed) | system | storage |
| `android.security.aapm_feature_disable_cellular_2g` | true | RO | system | storage |
| `android.security.aapm_feature_disable_install_unknown_sources` | true | RO | system | storage |
| `android.security.aapm_feature_usb_data_protection` | true | RO | system | storage |
| `android.security.aapm_feature_usb_data_protection_delay_disable_auto_only` | false | RO | system | code |
| `android.security.aapm_feature_usb_data_protection_disable_data_for_charger_upon_lock` | false | RO | system | code |
| `android.security.afl_api` | true | RO | system | storage |
| `android.security.asm_ignore_grace_period_exemption` | false | RO | system | code |
| `android.security.asm_opt_system_into_enforcement` | false | RO | system | code |
| `android.security.asm_restrictions_enabled` | true | RO | system | storage |
| `android.security.asm_restrictions_v2` | false | RO | system | code |
| `android.security.asm_toasts_enabled` | false | RO | system | code |
| `android.security.block_null_action_intents` | false | RO | system | code |
| `android.security.certificate_transparency_configuration` | true | RO | system | storage |
| `android.security.check_application_thread_called_by_system` | false | RO | system | code |
| `android.security.conscrypt_network_security_config` | false | RO | system | code |
| `android.security.content_uri_permission_apis` | true | RO | system | storage |
| `android.security.deprecate_bundle_defuse` | false | RO | system | code |
| `android.security.deprecate_uses_cleartext_traffic` | false | RO | system | code |
| `android.security.disable_adaptive_auth_counter_lock` | true | RO | system | storage |
| `android.security.enable_intent_firewall_component_class_filter` | true | RO | system | storage |
| `android.security.enable_intent_firewall_extra_key_value_filter` | true | RO | system | storage |
| `android.security.enable_intent_matching_flags` | true | RO (fixed) | system | storage |
| `android.security.enable_talisman_service` | false | RO | system | code |
| `android.security.enforce_intent_filter_match` | true | RO | system | storage |
| `android.security.extend_ecm_to_all_settings` | true | RO | system | storage |
| `android.security.fail_on_parcel_size_mismatch` | false | RO | system | code |
| `android.security.failed_auth_lock_toggle` | true | RO | system | storage |
| `android.security.frp_enforcement` | true | RO (fixed) | system | storage |
| `android.security.fsverity_api` | true | RO | system | storage |
| `android.security.implicit_uri_grants_restricted_for_send_action` | false | RO | system | code |
| `android.security.implicit_uri_grants_restricted_for_sendmultiple_imagecapture_actions` | false | RO | system | code |
| `android.security.internal_log_event_listener` | false | RO | system | code |
| `android.security.keyinfo_unlocked_device_required` | true | RO | system | storage |
| `android.security.keystore_grant_api` | true | RO | system | storage |
| `android.security.manage_lockout_end_time_in_service` | false | RO | system | code |
| `android.security.mgf1_digest_setter_v2` | true | RO (fixed) | system | storage |
| `android.security.prevent_intent_redirect` | true | RO (fixed) | system | storage |
| `android.security.prevent_intent_redirect_abort_or_throw_exception` | true | RO | system | storage |
| `android.security.prevent_intent_redirect_collect_nested_keys_on_server_if_not_collected` | true | RO (fixed) | system | storage |
| `android.security.prevent_intent_redirect_show_toast` | false | RO | system | code |
| `android.security.prevent_intent_redirect_show_toast_if_nested_keys_not_collected_r_w` | false | RO | system | code |
| `android.security.prevent_intent_redirect_throw_exception_if_nested_keys_not_collected` | false | RO | system | code |
| `android.security.protect_device_config_flags` | true | RO (fixed) | system | storage |
| `android.security.reset_auth_flags_and_metrics_in_lock_user` | false | RO | system | code |
| `android.security.scrypt_parameter_change` | true | RO | system | storage |
| `android.security.secure_lock_device` | true | RO | system | storage |
| `android.security.secure_lockdown` | true | RO | system | storage |
| `android.security.service_uprobestats` | false | RO | system | code |
| `android.security.should_trust_manager_listen_for_primary_auth` | false | RO | system | code |
| `android.security.software_ratelimiter` | true | RO | system | storage |
| `android.security.stop_recognizing_legacy_password_hashes` | false | RO | system | code |
| `android.security.subscribe_to_keyguard_locked_state_perm_priv_flag` | true | RO (fixed) | system | storage |
| `android.security.unlocked_storage_api` | false | RO | system | code |
| `android.security.wtf_bundle_defuse` | false | RO | system | code |

### `com.android.input.flags` (35 flags, 23 true)


| flag | value | RO/RW | container | from |
|---|---|---|---|---|
| `com.android.input.flags.a11y_crash_on_inconsistent_event_stream` | false | RO | system | code |
| `com.android.input.flags.abort_device_opening_on_enodev` | true | RO | system | storage |
| `com.android.input.flags.allow_transfer_of_entire_gesture` | true | RO | system | storage |
| `com.android.input.flags.clear_relative_axes_in_resampled_coords` | true | RO | system | storage |
| `com.android.input.flags.collect_palm_rejection_quality_metrics` | false | RO | system | code |
| `com.android.input.flags.connected_displays_associated_display_cursor_bugfix` | true | RO | system | storage |
| `com.android.input.flags.connected_displays_cursor` | true | RO | system | storage |
| `com.android.input.flags.deprecate_split_touch_apis` | false | RO | system | code |
| `com.android.input.flags.device_associations` | true | RO | system | storage |
| `com.android.input.flags.disable_reject_touch_on_stylus_hover` | false | RO | system | code |
| `com.android.input.flags.enable_alphabetic_keyboard_wake` | true | RO | system | storage |
| `com.android.input.flags.enable_button_state_verification` | false | RO | system | code |
| `com.android.input.flags.enable_display_topology_validation` | true | RO | system | storage |
| `com.android.input.flags.enable_inbound_event_verification` | false | RO | system | code |
| `com.android.input.flags.enable_input_policy_profile` | true | RO (fixed) | system | storage |
| `com.android.input.flags.enable_multi_device_input` | true | RO | system | storage |
| `com.android.input.flags.enable_multi_device_same_window_stream` | false | RO | system | code |
| `com.android.input.flags.enable_outbound_event_verification` | false | RO | system | code |
| `com.android.input.flags.enable_per_device_input_latency_metrics` | true | RO | system | storage |
| `com.android.input.flags.enable_prediction_pruning_via_jerk_thresholding` | true | RO (fixed) | system | storage |
| `com.android.input.flags.enable_v2_touchpad_typing_palm_rejection` | false | RO | system | code |
| `com.android.input.flags.input_device_view_behavior_api` | true | RO | system | storage |
| `com.android.input.flags.keyboard_repeat_keys` | true | RO | system | storage |
| `com.android.input.flags.low_level_tracing` | false | RO | system | code |
| `com.android.input.flags.override_key_behavior_permission_apis` | true | RO | system | storage |
| `com.android.input.flags.prevent_merging_input_pointer_devices` | true | RO | system | storage |
| `com.android.input.flags.rate_limit_user_activity_poke_in_dispatcher` | true | RO | system | storage |
| `com.android.input.flags.rotary_input_telemetry` | true | RO | system | storage |
| `com.android.input.flags.scale_cursor_speed_with_dpi` | true | RO | system | storage |
| `com.android.input.flags.set_input_device_kernel_wake` | true | RO | system | storage |
| `com.android.input.flags.show_pointers_for_partial_screenshare` | false | RO | system | code |
| `com.android.input.flags.simultaneous_outside_and_hover_fix` | true | RO | system | storage |
| `com.android.input.flags.use_cloned_screen_coordinates_as_raw` | true | RO | system | storage |
| `com.android.input.flags.use_separate_xy_dpi_scaling_for_mice` | false | RO | system | code |
| `com.android.input.flags.use_topology_aware_flag` | true | RO | system | storage |

### `com.android.server.notification` (16 flags, 16 true)


| flag | value | RO/RW | container | from |
|---|---|---|---|---|
| `com.android.server.notification.autogroup_summary_icon_update` | true | RO | system | storage |
| `com.android.server.notification.cross_app_polite_notifications` | true | RO | system | storage |
| `com.android.server.notification.expire_bitmaps` | true | RO | system | storage |
| `com.android.server.notification.log_cached_posts` | true | RO | system | storage |
| `com.android.server.notification.nm_binder_perf_reduce_zen_broadcasts` | true | RO | system | storage |
| `com.android.server.notification.nm_binder_perf_throttle_effects_suppressor_broadcast` | true | RO | system | storage |
| `com.android.server.notification.notification_force_group_singletons` | true | RO | system | storage |
| `com.android.server.notification.notification_lock_screen_settings` | true | RO | system | storage |
| `com.android.server.notification.notification_minimalism` | true | RO | system | storage |
| `com.android.server.notification.polite_notifications` | true | RO | system | storage |
| `com.android.server.notification.polite_notifications_attn_update` | true | RO | system | storage |
| `com.android.server.notification.prevent_zen_device_effects_while_driving` | true | RO | system | storage |
| `com.android.server.notification.random_conversation_ids` | true | RO | system | storage |
| `com.android.server.notification.refactor_attention_helper` | true | RO | system | storage |
| `com.android.server.notification.screenshare_notification_hiding` | true | RO | system | storage |
| `com.android.server.notification.use_ssm_user_switch_signal` | true | RO | system | storage |

