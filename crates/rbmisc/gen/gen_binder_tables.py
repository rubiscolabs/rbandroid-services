#!/usr/bin/env python3
"""Generates src/binder_data.rs and the method tables of docs/core/rbmisc.md from the AIDL files in
android/src (Android 16 QPR2) plus gen/IRoleManager.aidl (packages/modules/Permission, fetched from the
android16-qpr2-release branch). Run from anywhere:  python3 crates/rbmisc/gen/gen_binder_tables.py
The mapping dictionaries below are the single source of truth for which AIDL method is answered by which
core function and which canned reply the stub services give."""
import re, sys, os
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from aidl_methods import methods as parse_methods

ROOT = os.path.abspath(os.path.join(HERE, '..', '..', '..'))
B = os.path.join(ROOT, 'android/src/frameworks_base') + '/'
CRATE = os.path.join(ROOT, 'crates/rbmisc/src') + '/'
DOC = os.path.join(ROOT, 'docs/core/rbmisc.md')

def stripbrace(m):
    ow, ret, name, args = m
    ret = ret.lstrip('} ').strip()
    return (ow, ret, name, args)

# (descriptor, aidl path, service manager name, module group, core mapping, overrides)
S = []
def svc(desc, path, name, group, core=None, over=None, note=''):
    S.append(dict(desc=desc, path=path, name=name, group=group, core=core or {}, over=over or {}, note=note))

ZERO = {}
# ---- implemented cores -------------------------------------------------------------------------
svc('android.os.IPowerManager', B+'core/java/android/os/IPowerManager.aidl', 'power', 'power',
    core={
     'acquireWakeLock':'power::PowerManagerCore::acquire_wake_lock','acquireWakeLockWithUid':'power::PowerManagerCore::acquire_wake_lock',
     'acquireWakeLockAsync':'power::PowerManagerCore::acquire_wake_lock','releaseWakeLock':'power::PowerManagerCore::release_wake_lock',
     'releaseWakeLockAsync':'power::PowerManagerCore::release_wake_lock','updateWakeLockUids':'power::PowerManagerCore::update_wake_lock_uids',
     'updateWakeLockUidsAsync':'power::PowerManagerCore::update_wake_lock_uids','updateWakeLockWorkSource':'power::PowerManagerCore::update_wake_lock_work_source',
     'isWakeLockLevelSupported':'power::PowerManagerCore::is_wake_lock_level_supported','isWakeLockLevelSupportedWithDisplayId':'power::PowerManagerCore::is_wake_lock_level_supported',
     'userActivity':'power::PowerManagerCore::user_activity','wakeUp':'power::PowerManagerCore::wake_up','wakeUpWithDisplayId':'power::PowerManagerCore::wake_up',
     'goToSleep':'power::PowerManagerCore::go_to_sleep','goToSleepWithDisplayId':'power::PowerManagerCore::go_to_sleep','nap':'power::PowerManagerCore::nap',
     'getBrightnessConstraint':'power::PowerManagerCore::get_brightness_constraint','isInteractive':'power::PowerManagerCore::is_interactive',
     'isDisplayInteractive':'power::PowerManagerCore::is_display_interactive','areAutoPowerSaveModesEnabled':'power::PowerManagerCore::are_auto_power_save_modes_enabled',
     'isPowerSaveMode':'power::PowerManagerCore::is_power_save_mode','getPowerSaveState':'power::PowerManagerCore::get_power_save_state',
     'setPowerSaveModeEnabled':'power::PowerManagerCore::set_power_save_mode_enabled','isBatterySaverSupported':'power::PowerManagerCore::is_battery_saver_supported',
     'getPowerSaveModeTrigger':'power::PowerManagerCore::get_power_save_mode_trigger','isDeviceIdleMode':'power::PowerManagerCore::is_device_idle_mode',
     'isLightDeviceIdleMode':'power::PowerManagerCore::is_light_device_idle_mode','reboot':'power::PowerManagerCore::reboot',
     'rebootSafeMode':'power::PowerManagerCore::reboot_safe_mode','shutdown':'power::PowerManagerCore::shutdown','crash':'power::PowerManagerCore::crash',
     'getLastShutdownReason':'power::PowerManagerCore::get_last_shutdown_reason','getLastSleepReason':'power::PowerManagerCore::last_sleep_reason',
     'setStayOnSetting':'power::PowerManagerCore::set_stay_on_setting','boostScreenBrightness':'power::PowerManagerCore::boost_screen_brightness',
     'isScreenBrightnessBoosted':'power::PowerManagerCore::is_screen_brightness_boosted','setAttentionLight':'power::PowerManagerCore::set_attention_light',
     'isAmbientDisplayAvailable':'power::PowerManagerCore::is_ambient_display_available','suppressAmbientDisplay':'power::PowerManagerCore::suppress_ambient_display',
     'isAmbientDisplaySuppressedForToken':'power::PowerManagerCore::is_ambient_display_suppressed_for_token','isAmbientDisplaySuppressed':'power::PowerManagerCore::is_ambient_display_suppressed',
    },
    over={'setPowerModeChecked':'Bool(false)','isExemptFromLowPowerStandby':'Bool(true)','isReasonAllowedInLowPowerStandby':'Bool(true)','isFeatureAllowedInLowPowerStandby':'Bool(true)'})
svc('android.os.IUserManager', B+'core/java/android/os/IUserManager.aidl', 'user', 'user',
    core={k:'user::UserManagerCore::'+v for k,v in {
     'getProfileParentId':'get_profile_parent_id','getUsers':'get_users','getProfiles':'get_profiles','getProfileIds':'get_profile_ids','getProfileParent':'get_profile_parent',
     'isSameProfileGroup':'is_same_profile_group','isHeadlessSystemUserMode':'is_headless_system_user_mode','isUserOfType':'is_user_of_type','getUserInfo':'get_user_info',
     'getUserCreationTime':'get_user_creation_time','getUserSwitchability':'get_user_switchability','isUserSwitcherEnabled':'is_user_switcher_enabled','isRestricted':'is_restricted',
     'getUserSerialNumber':'get_user_serial_number','getUserHandle':'get_user_handle','getUserRestrictionSource':'get_user_restriction_source','getUserRestrictions':'get_user_restrictions',
     'hasBaseUserRestriction':'has_base_user_restriction','hasUserRestriction':'has_user_restriction','hasUserRestrictionOnAnyUser':'has_user_restriction_on_any_user',
     'setUserRestriction':'set_user_restriction','setApplicationRestrictions':'set_application_restrictions','getApplicationRestrictions':'get_application_restrictions',
     'getApplicationRestrictionsForUser':'get_application_restrictions','getDefaultGuestRestrictions':'get_default_guest_restrictions','setDefaultGuestRestrictions':'set_default_guest_restrictions',
     'isQuietModeEnabled':'is_quiet_mode_enabled','getProfileType':'get_profile_type','isDemoUser':'is_demo_user','isAdminUser':'is_admin_user','isUserUnlockingOrUnlocked':'is_user_unlocking_or_unlocked',
     'isUserUnlocked':'is_user_unlocked','isUserRunning':'is_user_running','isUserForeground':'is_user_foreground','isUserVisible':'is_user_visible','getVisibleUsers':'get_visible_users',
     'isForegroundUserAdmin':'is_foreground_user_admin','isUserNameSet':'is_user_name_set','getUserName':'get_user_name','getUserStartRealtime':'get_user_start_realtime',
     'getUserUnlockRealtime':'get_user_unlock_realtime','setUserName':'set_user_name','removeUser':'remove_user','createUserWithThrow':'create_user','getPrimaryUser':'get_primary_user',
     'getMainUserId':'get_main_user_id','isMainUser':'is_main_user','canAddMoreUsersOfType':'remaining_creatable_user_count','getRemainingCreatableUserCount':'remaining_creatable_user_count',
     'isUserTypeEnabled':'is_user_type_enabled','getUserLogoutability':'get_user_logoutability','getUserAccount':'get_user_account','setUserAccount':'set_user_account'}.items()},
    over={'getUserRestrictionSources':'EmptyList','getGuestUsers':'EmptyList','removeUserEvenWhenDisallowed':'Bool(false)','removeUserWhenPossible':'Int(-4)',
          'getUserRemovability':'Int(0)','requestQuietModeEnabled':'Bool(false)','canHaveRestrictedProfile':'Bool(false)','canAddPrivateProfile':'Bool(false)',
          'hasRestrictedProfiles':'Bool(false)','isPreCreated':'Bool(false)','markGuestForDeletion':'Bool(false)','getUserIcon':'Null','getCredentialOwnerProfile':'Int(0)',
          'getPreviousUserToEnterForeground':'Int(-10000)','getCommunalProfileId':'Int(-10000)','getCurrentAllowedNumberOfUsers':'Int(1)','getMainDisplayIdAssignedToUser':'Int(0)',
          'getBootUser':'Int(0)','canAddMoreProfilesToUser':'Bool(false)','getRemainingCreatableProfileCount':'Int(0)',
          'getPreInstallableSystemPackages':'Null','isSettingRestrictedForUser':'Bool(false)','someUserHasSeedAccount':'Bool(false)','someUserHasAccount':'Bool(false)',
          'getUserPropertiesCopy':'Null','createUserWithAttributes':'Throw(ServiceSpecific(6))','preCreateUserWithThrow':'Throw(ServiceSpecific(6))',
          'createProfileForUserWithThrow':'Throw(ServiceSpecific(6))','createRestrictedProfileWithThrow':'Throw(ServiceSpecific(6))',
          'createProfileForUserEvenWhenDisallowedWithThrow':'Throw(ServiceSpecific(6))'})
svc('android.app.IAlarmManager', B+'apex/jobscheduler/framework/java/android/app/IAlarmManager.aidl', 'alarm', 'alarm',
    core={k:'alarm::AlarmManagerCore::'+v for k,v in {'set':'set','setTime':'set_time','setTimeZone':'set_time_zone','remove':'remove','removeAll':'remove_all',
     'getNextWakeFromIdleTime':'get_next_wake_from_idle_time','getNextAlarmClock':'get_next_alarm_clock','canScheduleExactAlarms':'can_schedule_exact_alarms',
     'hasScheduleExactAlarm':'has_schedule_exact_alarm_for_user'}.items()}, over={'getConfigVersion':'Int(0)'})
svc('android.app.job.IJobScheduler', B+'apex/jobscheduler/framework/java/android/app/job/IJobScheduler.aidl', 'jobscheduler', 'job',
    core={k:'job::JobSchedulerCore::'+v for k,v in {'schedule':'schedule','enqueue':'enqueue','scheduleAsPackage':'schedule_as_package','cancel':'cancel','cancelAll':'cancel_all',
     'cancelAllInNamespace':'cancel_all_in_namespace','getAllPendingJobs':'get_all_pending_jobs','getAllPendingJobsInNamespace':'get_all_pending_jobs_in_namespace',
     'getPendingJob':'get_pending_job','getPendingJobReason':'get_pending_job_reasons','getPendingJobReasons':'get_pending_job_reasons','canRunUserInitiatedJobs':'can_run_user_initiated_jobs',
     'hasRunUserInitiatedJobsPermission':'can_run_user_initiated_jobs','getStartedJobs':'get_started_jobs'}.items()},
    over={'getPendingJobReasonsHistory':'EmptyList','getAllJobSnapshots':'EmptyList'})
svc('android.content.IClipboard', B+'core/java/android/content/IClipboard.aidl', 'clipboard', 'clipboard',
    core={k:'clipboard::ClipboardCore::'+v for k,v in {'setPrimaryClip':'set_primary_clip','setPrimaryClipAsPackage':'set_primary_clip_as_package','clearPrimaryClip':'clear_primary_clip',
     'getPrimaryClip':'get_primary_clip','getPrimaryClipDescription':'get_primary_clip_description','hasPrimaryClip':'has_primary_clip',
     'addPrimaryClipChangedListener':'add_primary_clip_changed_listener','removePrimaryClipChangedListener':'remove_primary_clip_changed_listener',
     'hasClipboardText':'has_clipboard_text','getPrimaryClipSource':'get_primary_clip_source',
     'areClipboardAccessNotificationsEnabledForUser':'are_clipboard_access_notifications_enabled_for_user',
     'setClipboardAccessNotificationsEnabledForUser':'set_clipboard_access_notifications_enabled_for_user'}.items()})
svc('android.app.IUiModeManager', B+'core/java/android/app/IUiModeManager.aidl', 'uimode', 'uimode',
    core={k:'uimode::UiModeCore::'+v for k,v in {'addCallback':'add_callback','removeCallback':'remove_callback','enableCarMode':'enable_car_mode','disableCarMode':'disable_car_mode',
     'disableCarModeByCallingPackage':'disable_car_mode','getCurrentModeType':'get_current_mode_type','setNightMode':'set_night_mode','getNightMode':'get_night_mode',
     'setNightModeCustomType':'set_night_mode_custom_type','getNightModeCustomType':'get_night_mode_custom_type','setAttentionModeThemeOverlay':'set_attention_mode_theme_overlay',
     'getAttentionModeThemeOverlay':'get_attention_mode_theme_overlay','setApplicationNightMode':'set_application_night_mode','isUiModeLocked':'is_ui_mode_locked',
     'isNightModeLocked':'is_night_mode_locked','setNightModeActivatedForCustomMode':'set_night_mode_activated_for_custom_mode','setNightModeActivated':'set_night_mode_activated',
     'getCustomNightModeStart':'get_custom_night_mode_start','setCustomNightModeStart':'set_custom_night_mode_start','getCustomNightModeEnd':'get_custom_night_mode_end',
     'setCustomNightModeEnd':'set_custom_night_mode_end','requestProjection':'request_projection','releaseProjection':'release_projection',
     'getProjectingPackages':'get_projecting_packages','getActiveProjectionTypes':'get_active_projection_types','getContrast':'get_contrast','getForceInvertState':'get_force_invert_state','getForceInvertOverrideState':'get_force_invert_override_state'}.items()},
    over={})
svc('android.app.ILocaleManager', B+'core/java/android/app/ILocaleManager.aidl', 'locale', 'uimode',
    core={k:'uimode::LocaleCore::'+v for k,v in {'setApplicationLocales':'set_application_locales','getApplicationLocales':'get_application_locales','getSystemLocales':'get_system_locales'}.items()},
    over={'getOverrideLocaleConfig':'Null'})
svc('android.os.IBatteryPropertiesRegistrar', B+'core/java/android/os/IBatteryPropertiesRegistrar.aidl', 'batteryproperties', 'battery',
    core={'getProperty':'battery::BatteryCore::get_property'}, over={})
svc('com.android.internal.app.IBatteryStats', B+'core/java/com/android/internal/app/IBatteryStats.aidl', 'batterystats', 'battery',
    core={'isCharging':'battery::BatteryCore::is_charging'},
    over={'computeBatteryTimeRemaining':'Long(-1)','computeChargeTimeRemaining':'Long(-1)'})
svc('android.os.IThermalService', B+'core/java/android/os/IThermalService.aidl', 'thermalservice', 'power',
    core={'getCurrentThermalStatus':'power::ThermalCore::get_current_thermal_status','registerThermalStatusListener':'power::ThermalCore::register_thermal_status_listener',
          'unregisterThermalStatusListener':'power::ThermalCore::unregister_thermal_status_listener','getThermalHeadroom':'power::ThermalCore::get_thermal_headroom'},
    over={'registerThermalEventListener':'Bool(true)','registerThermalEventListenerWithType':'Bool(true)','unregisterThermalEventListener':'Bool(true)',
          'registerThermalHeadroomListener':'Bool(true)','unregisterThermalHeadroomListener':'Bool(true)'})
svc('android.os.IDeviceIdleController', B+'apex/jobscheduler/framework/java/android/os/IDeviceIdleController.aidl', 'deviceidle', 'idle',
    core={k:'idle::DeviceIdleCore::'+v for k,v in {'addPowerSaveWhitelistApp':'add_power_save_whitelist_app','addPowerSaveWhitelistApps':'add_power_save_whitelist_apps',
     'removePowerSaveWhitelistApp':'remove_power_save_whitelist_app','removeSystemPowerWhitelistApp':'remove_system_power_whitelist_app',
     'restoreSystemPowerWhitelistApp':'restore_system_power_whitelist_app','getRemovedSystemPowerWhitelistApps':'get_removed_system_power_whitelist_apps',
     'getSystemPowerWhitelistExceptIdle':'get_system_power_whitelist_except_idle','getSystemPowerWhitelist':'get_system_power_whitelist','getUserPowerWhitelist':'get_user_power_whitelist',
     'getFullPowerWhitelistExceptIdle':'get_full_power_whitelist_except_idle','getFullPowerWhitelist':'get_full_power_whitelist','getAppIdWhitelistExceptIdle':'app_id_whitelist_except_idle',
     'getAppIdWhitelist':'app_id_whitelist','getAppIdUserWhitelist':'app_id_user_whitelist','getAppIdTempWhitelist':'app_id_temp_whitelist',
     'isPowerSaveWhitelistExceptIdleApp':'is_power_save_whitelist_except_idle_app','isPowerSaveWhitelistApp':'is_power_save_whitelist_app',
     'addPowerSaveTempWhitelistApp':'add_power_save_temp_whitelist_app','addPowerSaveTempWhitelistAppForMms':'add_power_save_temp_whitelist_app_for_mms',
     'addPowerSaveTempWhitelistAppForSms':'add_power_save_temp_whitelist_app_for_sms','whitelistAppTemporarily':'whitelist_app_temporarily','exitIdle':'exit_idle'}.items()})
svc('com.android.internal.statusbar.IStatusBarService', B+'core/java/com/android/internal/statusbar/IStatusBarService.aidl', 'statusbar', 'idle',
    core={k:'idle::StatusBarCore::'+v for k,v in {'expandNotificationsPanel':'expand_notifications_panel','collapsePanels':'collapse_panels','togglePanel':'toggle_panel',
     'disable':'disable','disable2':'disable2','setIconVisibility':'set_icon_visibility','expandSettingsPanel':'expand_settings_panel'}.items()},
    over={'getDisableFlags':'EmptyArray','registerStatusBar':'Null','registerStatusBarForAllDisplays':'Null','getLastSystemKey':'Int(-1)','isTracing':'Bool(false)','getNavBarMode':'Int(0)'})
RB = os.path.join(HERE, 'IRoleManager.aidl')
svc('android.app.role.IRoleManager', RB, 'role', 'role',
    core={k:'role::RoleManagerCore::'+v for k,v in {'isRoleAvailableAsUser':'is_role_available_as_user','isRoleHeldAsUser':'is_role_held_as_user','getRoleHoldersAsUser':'get_role_holders_as_user',
     'addRoleHolderAsUser':'add_role_holder_as_user','removeRoleHolderAsUser':'remove_role_holder_as_user','clearRoleHoldersAsUser':'clear_role_holders_as_user',
     'getDefaultApplicationAsUser':'get_default_application_as_user','setDefaultApplicationAsUser':'set_default_application_as_user',
     'addOnRoleHoldersChangedListenerAsUser':'add_on_role_holders_changed_listener_as_user','removeOnRoleHoldersChangedListenerAsUser':'remove_on_role_holders_changed_listener_as_user',
     'isBypassingRoleQualification':'is_bypassing_role_qualification','setBypassingRoleQualification':'set_bypassing_role_qualification',
     'isRoleFallbackEnabledAsUser':'is_role_fallback_enabled_as_user','setRoleFallbackEnabledAsUser':'set_role_fallback_enabled_as_user',
     'getHeldRolesFromControllerAsUser':'get_held_roles_from_controller_as_user','getBrowserRoleHolder':'get_browser_role_holder','setBrowserRoleHolder':'set_browser_role_holder',
     'getSmsRoleHolder':'get_sms_role_holder','getEmergencyRoleHolder':'get_emergency_role_holder','isRoleVisibleAsUser':'is_role_visible_as_user',
     'isApplicationVisibleForRoleAsUser':'is_application_visible_for_role_as_user','getDefaultHoldersForTestAsUser':'get_default_holders_for_test_as_user',
     'setDefaultHoldersForTestAsUser':'set_default_holders_for_test_as_user','setRoleVisibleForTestAsUser':'set_role_visible_for_test_as_user'}.items()},
    over={'getActiveUserForRoleAsUser':'Int(-10000)','setActiveUserForRoleAsUser':'Void','setRoleNamesFromControllerAsUser':'Void',
          'addRoleHolderFromControllerAsUser':'Bool(false)','removeRoleHolderFromControllerAsUser':'Bool(false)','isRoleVisibleForTestAsUser':'Bool(false)'})
# ---- stub services -------------------------------------------------------------------------------
svc('android.view.accessibility.IAccessibilityManager', B+'core/java/android/view/accessibility/IAccessibilityManager.aidl', 'accessibility', 'stubs',
    over={'addClient':'Long(0)','removeClient':'Bool(true)','getInstalledAccessibilityServiceList':'EmptyList','getEnabledAccessibilityServiceList':'EmptyList',
          'addAccessibilityInteractionConnection':'Int(-1)','getAccessibilityWindowId':'Int(-1)','getWindowToken':'Null','getAccessibilityShortcutTargets':'EmptyList',
          'getRecommendedTimeoutMillis':'Long(0)','isAccessibilityTargetAllowed':'Bool(true)','getA11yFeatureToTileMap':'EmptyBundle','getFocusStrokeWidth':'Int(0)','getFocusColor':'Int(0)'},
    note='accessibility is disabled: `addClient` returns state flags 0 (`STATE_FLAG_ACCESSIBILITY_ENABLED`=1, `TOUCH_EXPLORATION_ENABLED`=2 are never set); events are accepted and dropped.')
svc('android.view.autofill.IAutoFillManager', B+'core/java/android/view/autofill/IAutoFillManager.aidl', 'autofill', 'stubs',
    over={'addClient':'ResultCode(0)','startSession':'ResultCode(2147483647)','isServiceSupported':'ResultCode(0)','isServiceEnabled':'ResultCode(0)','isFieldClassificationEnabled':'ResultCode(0)'},
    note='autofill is disabled: every IResultReceiver call is answered with `send(code, null)` where code 0 = false/disabled, `startSession` -> `NO_SESSION` (Integer.MAX_VALUE).')
svc('android.view.contentcapture.IContentCaptureManager', B+'core/java/android/view/contentcapture/IContentCaptureManager.aidl', 'content_capture', 'stubs',
    over={'startSession':'ResultCode(20)','isContentCaptureFeatureEnabled':'ResultCode(2)'},
    note='content capture is disabled: `startSession` answers `STATE_DISABLED|STATE_NO_SERVICE` (0x14), `isContentCaptureFeatureEnabled` answers `RESULT_CODE_FALSE` (2).')
svc('com.android.internal.appwidget.IAppWidgetService', B+'core/java/com/android/internal/appwidget/IAppWidgetService.aidl', 'appwidget', 'stubs',
    over={'startListening':'EmptyList','getInstalledProvidersForProfile':'EmptyList','getAppWidgetIds':'EmptyArray','allocateAppWidgetId':'Int(0)','bindAppWidgetId':'Bool(false)',
          'hasBindAppWidgetPermission':'Bool(false)','isRequestPinAppWidgetSupported':'Bool(false)','requestPinAppWidget':'Bool(false)','isBoundWidgetPackage':'Bool(false)'},
    note='no widget host and no providers: queries are empty, binds fail.')
svc('android.app.ISearchManager', B+'core/java/android/app/ISearchManager.aidl', 'search', 'stubs', over={'getSearchablesInGlobalSearch':'EmptyList','getGlobalSearchActivities':'EmptyList'},
    note='no search provider.')
svc('android.content.pm.ILauncherApps', B+'core/java/android/content/pm/ILauncherApps.aidl', 'launcherapps', 'stubs',
    over={'getUserProfiles':'SingleUserHandleList','getPreInstalledSystemPackages':'EmptyList','getSuspendedPackageLauncherExtras':'Null'},
    note='LauncherApps is answered by the package core later (activity lists, enabled state); until then the queries are empty. Rubisco shell is the only launcher.')
svc('android.app.IWallpaperManager', B+'core/java/android/app/IWallpaperManager.aidl', 'wallpaper', 'stubs',
    over={'getWallpaperIdForUser':'Int(-1)','isWallpaperSupported':'Bool(false)','isSetWallpaperAllowed':'Bool(false)','isStaticWallpaper':'Bool(true)','getBitmapCrops':'EmptyList','getFutureBitmapCrops':'EmptyList'},
    note='no wallpaper engine: `getWallpaper` null, `hasNamedWallpaper` false, wallpapers unsupported.')
svc('android.app.backup.IBackupManager', B+'core/java/android/app/backup/IBackupManager.aidl', 'backup', 'stubs',
    over={'requestBackup':'Int(-2001)','requestBackupForUser':'Int(-2001)','listAllTransports':'EmptyArray','listAllTransportsForUser':'EmptyArray','getTransportWhitelist':'EmptyArray'},
    note='backup is disabled (`isBackupEnabled` false, `requestBackup` -> `ERROR_BACKUP_NOT_ALLOWED`).')
svc('android.print.IPrintManager', B+'core/java/android/print/IPrintManager.aidl', 'print', 'stubs', over={'getPrintJobInfos':'EmptyList','getPrintServices':'EmptyList','getPrintServiceRecommendations':'EmptyList'},
    note='printing is disabled.')
svc('android.content.pm.IShortcutService', B+'core/java/android/content/pm/IShortcutService.aidl', 'shortcut', 'stubs',
    over={'setDynamicShortcuts':'Bool(true)','addDynamicShortcuts':'Bool(true)','updateShortcuts':'Bool(true)','requestPinShortcut':'Bool(false)',
          'getMaxShortcutCountPerActivity':'Int(15)','getRemainingCallCount':'Int(10)','getRateLimitResetTime':'Long(0)','getIconMaxDimensions':'Int(0)','isRequestPinItemSupported':'Bool(false)','hasShareTargets':'Bool(false)'},
    note='shortcuts are accepted and dropped: set/add/update succeed, get* are empty.')
svc('com.android.internal.textservice.ITextServicesManager', B+'core/java/com/android/internal/textservice/ITextServicesManager.aidl', 'textservices', 'stubs',
    over={'getCurrentSpellChecker':'Null','isSpellCheckerEnabled':'Bool(false)','getEnabledSpellCheckers':'EmptyArray'}, note='no spell checker service.')

REPLY_BY_RET = lambda ret, args: (
    'Void' if ret == 'void' else
    'Bool(false)' if ret == 'boolean' else
    'Int(0)' if ret == 'int' else
    'Long(0)' if ret == 'long' else
    'Float(0.0)' if ret == 'float' else
    'EmptyList' if ret.startswith('List') or ret.startswith('ParceledListSlice') else
    'EmptyArray' if ret.endswith('[]') else
    'Null')
def default_reply(ret, args):
    if 'IResultReceiver' in args:
        return 'ResultCode(0)'
    return REPLY_BY_RET(ret, args)

# sources for existence check of core functions
src = {}
for f in os.listdir(CRATE):
    if f.endswith('.rs'): src[f[:-3]] = open(CRATE+f).read()
def exists(path):
    mod, ty, fn = path.split('::')
    return re.search(r'fn %s\b' % fn, src.get(mod, '')) is not None

out_rs = ['// @generated by the rbmisc table generator from android/src (Android 16 QPR2 AIDL). Do not edit by hand.\n',
          '// One `ServiceTable` per binder interface: every AIDL method in declaration order, with the answer\n',
          '// the adapter must give. `code` is the transaction code (FIRST_CALL_TRANSACTION + index).\n',
          'use super::binder::*;\n\n']
md = []
all_names = []
missing = []
for s in S:
    ms = [stripbrace(m) for m in parse_methods(s['path'])]
    name = re.sub(r'\W', '_', s['desc']).upper()
    all_names.append((s['desc'], name))
    rows = []
    used_over = set(); used_core = set()
    out_rs.append('pub static %s: ServiceTable = ServiceTable { descriptor: "%s", service_name: "%s", group: "%s", methods: &[\n' % (name, s['desc'], s['name'], s['group']))
    md.append('### `%s` (service `%s`, %d methods)\n\n' % (s['desc'], s['name'], len(ms)))
    if s['note']:
        md.append(s['note'] + '\n\n')
    md.append('| code | method | returns | answer |\n|---|---|---|---|\n')
    for i, (ow, ret, mname, args) in enumerate(ms):
        if mname in s['core']:
            p = s['core'][mname]
            if not exists(p): missing.append(p)
            ans = 'Answer::Core("%s")' % p
            human = '`%s`' % p.replace('::', '::')
            used_core.add(mname)
        else:
            r = s['over'].get(mname)
            if r: used_over.add(mname)
            r = r or default_reply(ret, args)
            ans = 'Answer::Stub(Reply::%s)' % r
            human = 'stub `%s`' % r
        # arguments cut to keep rows short
        a = re.sub(r'\s+', ' ', args)
        out_rs.append('  Method { code: %d, name: "%s", ret: "%s", args: "%s", oneway: %s, answer: %s },\n' % (i+1, mname, ret.replace('"','\\"'), a.replace('"','\\"'), 'true' if ow else 'false', ans))
        md.append('| %d | `%s%s` | `%s` | %s |\n' % (i+1, 'oneway ' if ow else '', mname, ret.replace('|','\\|'), human))
    md.append('\n')
    unknown = set(s['core']) - used_core | set(s['over']) - used_over
    if unknown: print('WARNING %s: unknown methods in mapping: %s' % (s['desc'], sorted(unknown)), file=sys.stderr)
    out_rs.append(']};\n\n')
out_rs.append('/// Every table, for lookup by descriptor.\npub static ALL: &[&ServiceTable] = &[\n')
for d, n in all_names:
    out_rs.append('  &%s,\n' % n)
out_rs.append('];\n')
open(CRATE+'binder_data.rs', 'w').write(''.join(out_rs))
if os.path.exists(DOC):
    doc = open(DOC).read()
    a, b = '<!-- BEGIN GENERATED METHOD TABLES -->', '<!-- END GENERATED METHOD TABLES -->'
    if a in doc and b in doc:
        doc = doc[:doc.index(a)+len(a)] + '\n\n' + ''.join(md) + doc[doc.index(b):]
        open(DOC, 'w').write(doc)
if missing: print('MISSING core fns:', missing, file=sys.stderr)
print('services', len(S), 'methods', sum(1 for _ in open(CRATE+'binder_data.rs')))
