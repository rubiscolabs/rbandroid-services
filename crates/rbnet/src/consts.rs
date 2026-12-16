//! Android constants, with the EXACT numbers of the Android 16 QPR2 source.
//!
//! Every block names the file it was read from (Connectivity module,
//! `packages/modules/Connectivity/framework/src/android/net/` unless noted).

// ---- NetworkCapabilities.java:484..776  NET_CAPABILITY_* (bit index in a long) ----
pub const NET_CAPABILITY_MMS: u32 = 0;
pub const NET_CAPABILITY_SUPL: u32 = 1;
pub const NET_CAPABILITY_DUN: u32 = 2;
pub const NET_CAPABILITY_FOTA: u32 = 3;
pub const NET_CAPABILITY_IMS: u32 = 4;
pub const NET_CAPABILITY_CBS: u32 = 5;
pub const NET_CAPABILITY_WIFI_P2P: u32 = 6;
pub const NET_CAPABILITY_IA: u32 = 7;
pub const NET_CAPABILITY_RCS: u32 = 8;
pub const NET_CAPABILITY_XCAP: u32 = 9;
pub const NET_CAPABILITY_EIMS: u32 = 10;
pub const NET_CAPABILITY_NOT_METERED: u32 = 11;
pub const NET_CAPABILITY_INTERNET: u32 = 12;
pub const NET_CAPABILITY_NOT_RESTRICTED: u32 = 13;
pub const NET_CAPABILITY_TRUSTED: u32 = 14;
pub const NET_CAPABILITY_NOT_VPN: u32 = 15;
pub const NET_CAPABILITY_VALIDATED: u32 = 16;
pub const NET_CAPABILITY_CAPTIVE_PORTAL: u32 = 17;
pub const NET_CAPABILITY_NOT_ROAMING: u32 = 18;
pub const NET_CAPABILITY_FOREGROUND: u32 = 19;
pub const NET_CAPABILITY_NOT_CONGESTED: u32 = 20;
pub const NET_CAPABILITY_NOT_SUSPENDED: u32 = 21;
pub const NET_CAPABILITY_OEM_PAID: u32 = 22;
pub const NET_CAPABILITY_MCX: u32 = 23;
pub const NET_CAPABILITY_PARTIAL_CONNECTIVITY: u32 = 24;
pub const NET_CAPABILITY_TEMPORARILY_NOT_METERED: u32 = 25;
pub const NET_CAPABILITY_OEM_PRIVATE: u32 = 26;
pub const NET_CAPABILITY_VEHICLE_INTERNAL: u32 = 27;
pub const NET_CAPABILITY_NOT_VCN_MANAGED: u32 = 28;
pub const NET_CAPABILITY_ENTERPRISE: u32 = 29;
pub const NET_CAPABILITY_VSIM: u32 = 30;
pub const NET_CAPABILITY_BIP: u32 = 31;
pub const NET_CAPABILITY_HEAD_UNIT: u32 = 32;
pub const NET_CAPABILITY_MMTEL: u32 = 33;
pub const NET_CAPABILITY_PRIORITIZE_LATENCY: u32 = 34;
pub const NET_CAPABILITY_PRIORITIZE_BANDWIDTH: u32 = 35;
pub const NET_CAPABILITY_LOCAL_NETWORK: u32 = 36;
pub const NET_CAPABILITY_NOT_BANDWIDTH_CONSTRAINED: u32 = 37;
/// `MAX_NET_CAPABILITY` (NetworkCapabilities.java:778).
pub const MAX_NET_CAPABILITY: u32 = NET_CAPABILITY_NOT_BANDWIDTH_CONSTRAINED;

// ---- NetworkCapabilities.java:1337..1396 TRANSPORT_* ----
pub const TRANSPORT_CELLULAR: u32 = 0;
pub const TRANSPORT_WIFI: u32 = 1;
pub const TRANSPORT_BLUETOOTH: u32 = 2;
pub const TRANSPORT_ETHERNET: u32 = 3;
pub const TRANSPORT_VPN: u32 = 4;
pub const TRANSPORT_WIFI_AWARE: u32 = 5;
pub const TRANSPORT_LOWPAN: u32 = 6;
pub const TRANSPORT_TEST: u32 = 7;
pub const TRANSPORT_USB: u32 = 8;
pub const TRANSPORT_THREAD: u32 = 9;
pub const TRANSPORT_SATELLITE: u32 = 10;
pub const MIN_TRANSPORT: u32 = TRANSPORT_CELLULAR;
pub const MAX_TRANSPORT: u32 = TRANSPORT_SATELLITE;

/// `NetworkCapabilities.LINK_BANDWIDTH_UNSPECIFIED`.
pub const LINK_BANDWIDTH_UNSPECIFIED: i32 = 0;
/// `NetworkCapabilities.SIGNAL_STRENGTH_UNSPECIFIED` (NetworkCapabilities.java:1905).
pub const SIGNAL_STRENGTH_UNSPECIFIED: i32 = i32::MIN;

// ---- ConnectivityManager.java:564..754 legacy TYPE_* ----
pub const TYPE_NONE: i32 = -1;
pub const TYPE_MOBILE: i32 = 0;
pub const TYPE_WIFI: i32 = 1;
pub const TYPE_MOBILE_MMS: i32 = 2;
pub const TYPE_MOBILE_SUPL: i32 = 3;
pub const TYPE_MOBILE_DUN: i32 = 4;
pub const TYPE_MOBILE_HIPRI: i32 = 5;
pub const TYPE_WIMAX: i32 = 6;
pub const TYPE_BLUETOOTH: i32 = 7;
pub const TYPE_DUMMY: i32 = 8;
pub const TYPE_ETHERNET: i32 = 9;
pub const TYPE_MOBILE_FOTA: i32 = 10;
pub const TYPE_MOBILE_IMS: i32 = 11;
pub const TYPE_MOBILE_CBS: i32 = 12;
pub const TYPE_WIFI_P2P: i32 = 13;
pub const TYPE_MOBILE_IA: i32 = 14;
pub const TYPE_MOBILE_EMERGENCY: i32 = 15;
pub const TYPE_PROXY: i32 = 16;
pub const TYPE_VPN: i32 = 17;
pub const TYPE_TEST: i32 = 18;
/// `ConnectivityManager.MAX_NETWORK_TYPE` (= TYPE_TEST).
pub const MAX_NETWORK_TYPE: i32 = TYPE_TEST;

// ---- ConnectivityManager.java:4508..4534 callback message codes (Message.what) ----
pub const CALLBACK_PRECHECK: i32 = 1;
pub const CALLBACK_AVAILABLE: i32 = 2;
pub const CALLBACK_LOSING: i32 = 3;
pub const CALLBACK_LOST: i32 = 4;
pub const CALLBACK_UNAVAIL: i32 = 5;
pub const CALLBACK_CAP_CHANGED: i32 = 6;
pub const CALLBACK_IP_CHANGED: i32 = 7;
pub const CALLBACK_SUSPENDED: i32 = 9;
pub const CALLBACK_RESUMED: i32 = 10;
pub const CALLBACK_BLK_CHANGED: i32 = 11;
pub const CALLBACK_LOCAL_NETWORK_INFO_CHANGED: i32 = 12;
pub const CALLBACK_RESERVED: i32 = 13;

// ---- ConnectivityManager.java:842..988 BLOCKED_* ----
pub const BLOCKED_REASON_NONE: i32 = 0;
pub const BLOCKED_REASON_BATTERY_SAVER: i32 = 1 << 0;
pub const BLOCKED_REASON_DOZE: i32 = 1 << 1;
pub const BLOCKED_REASON_APP_STANDBY: i32 = 1 << 2;
pub const BLOCKED_REASON_RESTRICTED_MODE: i32 = 1 << 3;
pub const BLOCKED_REASON_LOCKDOWN_VPN: i32 = 1 << 4;
pub const BLOCKED_REASON_LOW_POWER_STANDBY: i32 = 1 << 5;
pub const BLOCKED_REASON_APP_BACKGROUND: i32 = 1 << 6;
pub const BLOCKED_REASON_OEM_DENY: i32 = 1 << 7;
pub const BLOCKED_REASON_NETWORK_RESTRICTED: i32 = 1 << 8;
pub const BLOCKED_METERED_REASON_DATA_SAVER: i32 = 1 << 16;
pub const BLOCKED_METERED_REASON_USER_RESTRICTED: i32 = 1 << 17;
pub const BLOCKED_METERED_REASON_ADMIN_DISABLED: i32 = 1 << 18;
pub const BLOCKED_METERED_REASON_MASK: i32 = 0xffff0000u32 as i32;

// ---- ConnectivityManager.java:6014..6031 ----
pub const RESTRICT_BACKGROUND_STATUS_DISABLED: i32 = 1;
pub const RESTRICT_BACKGROUND_STATUS_WHITELISTED: i32 = 2;
pub const RESTRICT_BACKGROUND_STATUS_ENABLED: i32 = 3;

/// `ConnectivityManager.REQUEST_ID_UNSET` / `NetworkRequest.FIRST_REQUEST_ID`.
pub const REQUEST_ID_UNSET: i32 = 0;
pub const FIRST_REQUEST_ID: i32 = 1;
pub const REQUEST_ID_NONE: i32 = -1;

/// `NetworkCallback.FLAG_INCLUDE_LOCATION_INFO` (ConnectivityManager.java:4114).
pub const FLAG_INCLUDE_LOCATION_INFO: i32 = 1;

// ---- ConnectivityManager string constants for the sticky legacy broadcast ----
pub const CONNECTIVITY_ACTION: &str = "android.net.conn.CONNECTIVITY_CHANGE";
pub const EXTRA_NETWORK_INFO: &str = "networkInfo";
pub const EXTRA_NETWORK_TYPE: &str = "networkType";
pub const EXTRA_IS_FAILOVER: &str = "isFailover";
pub const EXTRA_OTHER_NETWORK_INFO: &str = "otherNetwork";
pub const EXTRA_NO_CONNECTIVITY: &str = "noConnectivity";
pub const EXTRA_REASON: &str = "reason";
pub const EXTRA_EXTRA_INFO: &str = "extraInfo";
pub const EXTRA_INET_CONDITION: &str = "inetCondition";

// ---- Android UIDs (android.os.Process / UserHandle) ----
pub const ROOT_UID: i32 = 0;
pub const SYSTEM_UID: i32 = 1000;
pub const FIRST_APPLICATION_UID: i32 = 10000;
pub const LAST_APPLICATION_UID: i32 = 19999;
pub const PER_USER_RANGE: i32 = 100_000;
pub const INVALID_UID: i32 = -1;
/// `Process.FIRST_SDK_SANDBOX_UID` (20000).
pub const FIRST_SDK_SANDBOX_UID: i32 = 20000;

// ---- Permission names the service checks (via Host::check_permission) ----
pub const PERM_ACCESS_NETWORK_STATE: &str = "android.permission.ACCESS_NETWORK_STATE";
pub const PERM_CHANGE_NETWORK_STATE: &str = "android.permission.CHANGE_NETWORK_STATE";
pub const PERM_WRITE_SETTINGS: &str = "android.permission.WRITE_SETTINGS";
pub const PERM_INTERNET: &str = "android.permission.INTERNET";
pub const PERM_CONTROL_VPN: &str = "android.permission.CONTROL_VPN";
pub const PERM_NETWORK_STACK: &str = "android.permission.NETWORK_STACK";
pub const PERM_NETWORK_SETTINGS: &str = "android.permission.NETWORK_SETTINGS";
pub const PERM_MAINLINE_NETWORK_STACK: &str = "android.permission.MAINLINE_NETWORK_STACK";
pub const PERM_CONNECTIVITY_USE_RESTRICTED_NETWORKS: &str =
    "android.permission.CONNECTIVITY_USE_RESTRICTED_NETWORKS";
pub const PERM_MANAGE_NETWORK_POLICY: &str = "android.permission.MANAGE_NETWORK_POLICY";
pub const PERM_OBSERVE_NETWORK_POLICY: &str = "android.permission.OBSERVE_NETWORK_POLICY";
pub const PERM_ACCESS_WIFI_STATE: &str = "android.permission.ACCESS_WIFI_STATE";
pub const PERM_CHANGE_WIFI_STATE: &str = "android.permission.CHANGE_WIFI_STATE";
pub const PERM_BIND_VPN_SERVICE: &str = "android.permission.BIND_VPN_SERVICE";

// ---- NetworkCapabilities bit-sets (NetworkCapabilities.java:782..850,
//      staticlibs/framework/.../NetworkCapabilitiesUtils.java) ----
const fn bit(n: u32) -> u64 {
    1u64 << n
}
pub const ALL_VALID_CAPABILITIES: u64 = (2u64 << MAX_NET_CAPABILITY) - 1;
pub const MUTABLE_CAPABILITIES: u64 = bit(NET_CAPABILITY_TRUSTED)
    | bit(NET_CAPABILITY_VALIDATED)
    | bit(NET_CAPABILITY_CAPTIVE_PORTAL)
    | bit(NET_CAPABILITY_NOT_ROAMING)
    | bit(NET_CAPABILITY_FOREGROUND)
    | bit(NET_CAPABILITY_NOT_CONGESTED)
    | bit(NET_CAPABILITY_NOT_SUSPENDED)
    | bit(NET_CAPABILITY_PARTIAL_CONNECTIVITY)
    | bit(NET_CAPABILITY_TEMPORARILY_NOT_METERED)
    | bit(NET_CAPABILITY_NOT_VCN_MANAGED)
    | bit(NET_CAPABILITY_HEAD_UNIT);
/// "TRUSTED and NOT_VCN_MANAGED are mutable but requestable" (NetworkCapabilities.java:813).
pub const NON_REQUESTABLE_CAPABILITIES: u64 = MUTABLE_CAPABILITIES
    & !bit(NET_CAPABILITY_TRUSTED)
    & !bit(NET_CAPABILITY_NOT_VCN_MANAGED);
/// DEFAULT_CAPABILITIES with SdkLevel >= V (adds NOT_BANDWIDTH_CONSTRAINED).
pub const DEFAULT_CAPABILITIES: u64 = bit(NET_CAPABILITY_NOT_RESTRICTED)
    | bit(NET_CAPABILITY_TRUSTED)
    | bit(NET_CAPABILITY_NOT_VPN)
    | bit(NET_CAPABILITY_NOT_BANDWIDTH_CONSTRAINED);
/// Capabilities only ConnectivityService itself may set (NetworkCapabilities.java:845).
pub const CONNECTIVITY_MANAGED_CAPABILITIES: u64 = bit(NET_CAPABILITY_VALIDATED)
    | bit(NET_CAPABILITY_CAPTIVE_PORTAL)
    | bit(NET_CAPABILITY_FOREGROUND)
    | bit(NET_CAPABILITY_PARTIAL_CONNECTIVITY);
pub const RESTRICTED_CAPABILITIES: u64 = bit(NET_CAPABILITY_BIP)
    | bit(NET_CAPABILITY_CBS)
    | bit(NET_CAPABILITY_DUN)
    | bit(NET_CAPABILITY_EIMS)
    | bit(NET_CAPABILITY_ENTERPRISE)
    | bit(NET_CAPABILITY_FOTA)
    | bit(NET_CAPABILITY_IA)
    | bit(NET_CAPABILITY_IMS)
    | bit(NET_CAPABILITY_MCX)
    | bit(NET_CAPABILITY_RCS)
    | bit(NET_CAPABILITY_VEHICLE_INTERNAL)
    | bit(NET_CAPABILITY_VSIM)
    | bit(NET_CAPABILITY_XCAP)
    | bit(NET_CAPABILITY_MMTEL);
pub const FORCE_RESTRICTED_CAPABILITIES: u64 =
    bit(NET_CAPABILITY_ENTERPRISE) | bit(NET_CAPABILITY_OEM_PAID) | bit(NET_CAPABILITY_OEM_PRIVATE);
pub const UNRESTRICTED_CAPABILITIES: u64 = bit(NET_CAPABILITY_INTERNET)
    | bit(NET_CAPABILITY_MMS)
    | bit(NET_CAPABILITY_SUPL)
    | bit(NET_CAPABILITY_WIFI_P2P);
/// `NetworkRequest.Builder.VCN_SUPPORTED_CAPABILITIES` (NetworkRequest.java).
pub const VCN_SUPPORTED_CAPABILITIES: [u32; 15] = [
    NET_CAPABILITY_CAPTIVE_PORTAL,
    NET_CAPABILITY_DUN,
    NET_CAPABILITY_FOREGROUND,
    NET_CAPABILITY_INTERNET,
    NET_CAPABILITY_NOT_CONGESTED,
    NET_CAPABILITY_NOT_METERED,
    NET_CAPABILITY_NOT_RESTRICTED,
    NET_CAPABILITY_NOT_ROAMING,
    NET_CAPABILITY_NOT_SUSPENDED,
    NET_CAPABILITY_NOT_VPN,
    NET_CAPABILITY_PARTIAL_CONNECTIVITY,
    NET_CAPABILITY_TEMPORARILY_NOT_METERED,
    NET_CAPABILITY_TRUSTED,
    NET_CAPABILITY_VALIDATED,
    NET_CAPABILITY_NOT_BANDWIDTH_CONSTRAINED,
];

/// Bit of capability `c` in a capability long.
pub const fn cap_bit(c: u32) -> u64 {
    bit(c)
}

// ---- netd / fwmark (system/netd include/Fwmark.h, Permission.h, RouteController.h) ----
/// `Fwmark` bit layout: netId 0..15, explicitlySelected 16, protectedFromVpn 17,
/// permission 18..19, uidBillingDone 20.
pub const FWMARK_NET_ID_MASK: u32 = 0xffff;
pub const FWMARK_EXPLICIT: u32 = 1 << 16;
pub const FWMARK_PROTECTED: u32 = 1 << 17;
pub const FWMARK_PERMISSION_SHIFT: u32 = 18;
pub const FWMARK_PERMISSION_MASK: u32 = 0x3 << 18;
pub const PERMISSION_NONE: u32 = 0;
pub const PERMISSION_NETWORK: u32 = 1;
pub const PERMISSION_SYSTEM: u32 = 3;
