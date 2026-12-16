//! `sensorservice` (`android.gui.ISensorServer`, libsensor's hand-written binder interface): a device WITHOUT sensors.
//!
//! libsensor's `SensorManager::getInstanceForPackage` (what `SystemSensorManager` calls in every process that asks for the SENSOR_SERVICE) waits
//! for the service with a retry loop that never ends: `I libbinder.ServiceManagerCppClient: Waiting for service 'sensorservice'` every 5 s on the
//! main thread, so Launcher3 (NexusLauncher) never drew its first frame. The service answers the three list queries with an empty list and
//! refuses connections, which is the truth for this system (the PM reports no sensor feature either).
//!
//! Wire format (frameworks/native/libs/sensor/ISensorServer.cpp, Android 16; plain `Parcel`, no exception header): `GET_SENSOR_LIST(opPackage)`,
//! `GET_DYNAMIC_SENSOR_LIST(opPackage)` and `GET_RUNTIME_SENSOR_LIST(deviceId, opPackage)` reply `uint32 count` (0); `CREATE_SENSOR_EVENT_CONNECTION`
//! and `CREATE_SENSOR_DIRECT_CONNECTION` reply a null strong binder; `ENABLE_DATA_INJECTION` and `SET_OPERATION_PARAMETER` reply `int32 status`.

use rbbinder::status::*;
use rbbinder::{Parcel, Remotable, SpIBinder, StatusT};

pub const SERVICE: &str = "sensorservice";
pub const DESCRIPTOR: &str = "android.gui.ISensorServer";

const GET_SENSOR_LIST: u32 = 1;
const CREATE_SENSOR_EVENT_CONNECTION: u32 = 2;
const ENABLE_DATA_INJECTION: u32 = 3;
const GET_DYNAMIC_SENSOR_LIST: u32 = 4;
const CREATE_SENSOR_DIRECT_CONNECTION: u32 = 5;
const SET_OPERATION_PARAMETER: u32 = 6;
const GET_RUNTIME_SENSOR_LIST: u32 = 7;

pub struct SensorServer;

impl Remotable for SensorServer {
    fn descriptor(&self) -> String {
        DESCRIPTOR.into()
    }
    fn on_transact(&self, code: u32, data: &mut Parcel, reply: &mut Parcel, _flags: u32) -> StatusT {
        if !data.enforce_interface(DESCRIPTOR) {
            return BAD_TYPE;
        }
        match code {
            GET_SENSOR_LIST | GET_DYNAMIC_SENSOR_LIST | GET_RUNTIME_SENSOR_LIST => reply.write_i32(0), // uint32 count
            CREATE_SENSOR_EVENT_CONNECTION | CREATE_SENSOR_DIRECT_CONNECTION => reply.write_strong_binder(None),
            ENABLE_DATA_INJECTION | SET_OPERATION_PARAMETER => reply.write_i32(INVALID_OPERATION),
            _ => return UNKNOWN_TRANSACTION,
        }
        OK
    }
}

pub fn binder() -> SpIBinder {
    SpIBinder::new_local(SensorServer)
}
