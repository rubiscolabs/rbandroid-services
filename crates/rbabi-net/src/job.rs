//! `android.app.job.JobInfo`, `JobWorkItem`, `JobParameters` (apex/jobscheduler/framework/java/android/app/job/*.java
//! `writeToParcel` / `CREATOR`, Android 16 QPR2).
//!
//! A [`JobInfo`] keeps the exact parcel bytes it was read from (`raw`), so `getPendingJob` and persistence hand back
//! precisely what the app wrote; the scheduling fields are parsed out of it. (Binder objects inside `transientExtras` are
//! not supported: they cannot be carried as bytes.)

use rbabi_intent::{Bundle, ClipData, ComponentName, Intent, NamedParcelable, PersistableBundle, Uri};
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable, SpIBinder};

use crate::caps::NetworkRequest;
use crate::net::Network;
use crate::util::*;

fn abi<T>(r: std::result::Result<T, rbabi_intent::AbiError>) -> PResult<T> {
    r.map_err(|_| BAD_VALUE)
}

/// The scheduling-relevant fields of a `JobInfo`, plus its exact parcel bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct JobInfo {
    pub raw: Vec<u8>,
    pub id: i32,
    pub extras: Option<PersistableBundle>,
    pub transient_extras: Option<Bundle>,
    pub clip_data: Option<(ClipData, i32)>,
    pub service: ComponentName,
    pub constraint_flags: i32,
    pub trigger_content_uris: Vec<(Uri, i32)>,
    pub trigger_content_update_delay: i64,
    pub trigger_content_max_delay: i64,
    pub network_request: Option<rbnet::caps::NetworkRequest>,
    pub network_download_bytes: i64,
    pub network_upload_bytes: i64,
    pub minimum_network_chunk_bytes: i64,
    pub min_latency_millis: i64,
    pub max_execution_delay_millis: i64,
    pub is_periodic: bool,
    pub is_persisted: bool,
    pub interval_millis: i64,
    pub flex_millis: i64,
    pub initial_backoff_millis: i64,
    pub backoff_policy: i32,
    pub has_early_constraint: bool,
    pub has_late_constraint: bool,
    pub bias: i32,
    pub priority: i32,
    pub flags: i32,
    pub debug_tags: Vec<String>,
    pub trace_tag: Option<String>,
}

impl Parcelable for JobInfo {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_bytes_padded(&self.raw);
    }

    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let start = p.data_position();
        let id = p.read_i32()?;
        let extras = abi(PersistableBundle::read_nullable(p))?;
        let transient_extras = abi(Bundle::read_nullable(p))?;
        let clip_data = if p.read_i32()? != 0 {
            let c = ClipData::read_from_parcel(p)?;
            Some((c, p.read_i32()?))
        } else {
            None
        };
        // `writeParcelable(service)`: class name then ComponentName
        let cls = p.read_string16()?.ok_or(UNEXPECTED_NULL)?;
        if cls != ComponentName::CLASS_NAME {
            return Err(BAD_VALUE);
        }
        let service = ComponentName::read_from_parcel(p)?;
        let constraint_flags = p.read_i32()?;
        // `createTypedArray(TriggerContentUri.CREATOR)`: count / -1, each typed object (Uri + int flags)
        let n = p.read_i32()?;
        let mut trigger_content_uris = Vec::new();
        if n > 0 {
            if n as usize > p.data_avail() / 4 {
                return Err(BAD_VALUE);
            }
            for _ in 0..n {
                if p.read_i32()? == 0 {
                    return Err(BAD_VALUE);
                }
                let u = Uri::read_from_parcel(p)?;
                trigger_content_uris.push((u, p.read_i32()?));
            }
        }
        let trigger_content_update_delay = p.read_i64()?;
        let trigger_content_max_delay = p.read_i64()?;
        let network_request = if p.read_i32()? != 0 { Some(NetworkRequest::read_from_parcel(p)?.0) } else { None };
        let network_download_bytes = p.read_i64()?;
        let network_upload_bytes = p.read_i64()?;
        let minimum_network_chunk_bytes = p.read_i64()?;
        let min_latency_millis = p.read_i64()?;
        let max_execution_delay_millis = p.read_i64()?;
        let is_periodic = p.read_i32()? == 1;
        let is_persisted = p.read_i32()? == 1;
        let interval_millis = p.read_i64()?;
        let flex_millis = p.read_i64()?;
        let initial_backoff_millis = p.read_i64()?;
        let backoff_policy = p.read_i32()?;
        let has_early_constraint = p.read_i32()? == 1;
        let has_late_constraint = p.read_i32()? == 1;
        let bias = p.read_i32()?;
        let priority = p.read_i32()?;
        let flags = p.read_i32()?;
        let nt = p.read_i32()?;
        if nt < 0 || nt as usize > p.data_avail() / 4 {
            return Err(BAD_VALUE);
        }
        let mut debug_tags = Vec::new();
        for _ in 0..nt {
            debug_tags.push(p.read_string16()?.ok_or(BAD_VALUE)?); // "malformed parcel"
        }
        let trace_tag = p.read_string16()?;
        let end = p.data_position();
        let raw = p.data()[start..end].to_vec();
        Ok(JobInfo {
            raw,
            id,
            extras,
            transient_extras,
            clip_data,
            service,
            constraint_flags,
            trigger_content_uris,
            trigger_content_update_delay,
            trigger_content_max_delay,
            network_request,
            network_download_bytes,
            network_upload_bytes,
            minimum_network_chunk_bytes,
            min_latency_millis,
            max_execution_delay_millis,
            is_periodic,
            is_persisted,
            interval_millis,
            flex_millis,
            initial_backoff_millis,
            backoff_policy,
            has_early_constraint,
            has_late_constraint,
            bias,
            priority,
            flags,
            debug_tags,
            trace_tag,
        })
    }
}
impl NamedParcelable for JobInfo {
    const CLASS_NAME: &'static str = "android.app.job.JobInfo";
}

/// `JobInfo.getNetworkType()` derived from the request (`NETWORK_TYPE_*`: NONE 0, ANY 1, UNMETERED 2, NOT_ROAMING 3, CELLULAR 4).
pub fn network_type(r: Option<&rbnet::caps::NetworkRequest>) -> i32 {
    use rbnet::consts::*;
    match r {
        None => 0,
        Some(r) => {
            let c = &r.network_capabilities;
            if c.has_capability(NET_CAPABILITY_NOT_METERED) {
                2
            } else if c.has_capability(NET_CAPABILITY_NOT_ROAMING) {
                3
            } else if c.has_transport(TRANSPORT_CELLULAR) {
                4
            } else {
                1
            }
        }
    }
}

/// `JobWorkItem`: `[1 + Intent | 0]`, PersistableBundle extras, long download, upload, minimumChunk, int deliveryCount, int workId.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JobWorkItem {
    pub intent: Option<Intent>,
    pub extras: Option<PersistableBundle>,
    pub network_download_bytes: i64,
    pub network_upload_bytes: i64,
    pub minimum_chunk_bytes: i64,
    pub delivery_count: i32,
    pub work_id: i32,
}

impl Parcelable for JobWorkItem {
    fn write_to_parcel(&self, p: &mut Parcel) {
        match &self.intent {
            Some(i) => {
                p.write_i32(1);
                i.write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        PersistableBundle::write_nullable(p, self.extras.as_ref());
        p.write_i64(self.network_download_bytes);
        p.write_i64(self.network_upload_bytes);
        p.write_i64(self.minimum_chunk_bytes);
        p.write_i32(self.delivery_count);
        p.write_i32(self.work_id);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let intent = if p.read_i32()? != 0 { Some(Intent::read_from_parcel(p)?) } else { None };
        Ok(JobWorkItem {
            intent,
            extras: abi(PersistableBundle::read_nullable(p))?,
            network_download_bytes: p.read_i64()?,
            network_upload_bytes: p.read_i64()?,
            minimum_chunk_bytes: p.read_i64()?,
            delivery_count: p.read_i32()?,
            work_id: p.read_i32()?,
        })
    }
}
impl NamedParcelable for JobWorkItem {
    const CLASS_NAME: &'static str = "android.app.job.JobWorkItem";
}

/// What `IJobService.startJob` carries (`JobParameters.writeToParcel`).
#[derive(Debug, Clone)]
pub struct JobParameters {
    pub job_id: i32,
    pub namespace: Option<String>,
    pub extras: Option<PersistableBundle>,
    pub transient_extras: Option<Bundle>,
    pub clip_data: Option<(ClipData, i32)>,
    pub callback: Option<SpIBinder>,
    pub override_deadline_expired: bool,
    pub is_expedited: bool,
    pub is_user_initiated: bool,
    pub triggered_content_uris: Vec<Uri>,
    pub triggered_content_authorities: Vec<String>,
    pub network: Option<rbnet::model::Network>,
    pub stop_reason: i32,
    pub internal_stop_reason: i32,
    pub debug_stop_reason: Option<String>,
}

impl JobParameters {
    pub fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.job_id);
        p.write_string16(self.namespace.as_deref());
        PersistableBundle::write_nullable(p, self.extras.as_ref());
        Bundle::write_nullable(p, self.transient_extras.as_ref());
        match &self.clip_data {
            Some((c, f)) => {
                p.write_i32(1);
                c.write_to_parcel(p);
                p.write_i32(*f);
            }
            None => p.write_i32(0),
        }
        p.write_strong_binder(self.callback.as_ref());
        p.write_i32(self.override_deadline_expired as i32);
        p.write_bool(self.is_expedited);
        p.write_bool(self.is_user_initiated);
        write_typed_seq(p, Some(&self.triggered_content_uris));
        let a: Vec<Option<String>> = self.triggered_content_authorities.iter().cloned().map(Some).collect();
        p.write_string_array(if a.is_empty() { None } else { Some(&a) });
        match self.network {
            Some(n) => {
                p.write_i32(1);
                Network(n).write_to_parcel(p);
            }
            None => p.write_i32(0),
        }
        p.write_i32(self.stop_reason);
        p.write_i32(self.internal_stop_reason);
        p.write_string16(self.debug_stop_reason.as_deref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JobInfo as `JobInfo.writeToParcel` writes it for `Builder(7, svc).setRequiredNetworkType(UNMETERED)-less` defaults.
    fn minimal(id: i32) -> Vec<u8> {
        let mut p = Parcel::new();
        p.write_i32(id);
        PersistableBundle::write_nullable(&mut p, Some(&PersistableBundle::new()));
        Bundle::write_nullable(&mut p, Some(&Bundle::new()));
        p.write_i32(0); // no clip
        p.write_string16(Some("android.content.ComponentName"));
        ComponentName::new("com.example.app", "com.example.app.Work").write_to_parcel(&mut p);
        p.write_i32(1 | 2); // charging | battery not low
        p.write_i32(-1); // no trigger uris
        p.write_i64(-1);
        p.write_i64(-1);
        p.write_i32(0); // no network request
        p.write_i64(-1);
        p.write_i64(-1);
        p.write_i64(-1);
        p.write_i64(0); // min latency
        p.write_i64(0); // max execution delay
        p.write_i32(0); // periodic
        p.write_i32(1); // persisted
        p.write_i64(0);
        p.write_i64(0);
        p.write_i64(30_000);
        p.write_i32(1); // exponential
        p.write_i32(0);
        p.write_i32(0);
        p.write_i32(0); // bias
        p.write_i32(300); // priority
        p.write_i32(0); // flags
        p.write_i32(1); // debug tags
        p.write_string16(Some("tag"));
        p.write_string16(None);
        p.data().to_vec()
    }

    #[test]
    fn job_info_parse_and_raw_roundtrip() {
        let bytes = minimal(7);
        let mut p = Parcel::from_bytes(bytes.clone());
        let j = JobInfo::read_from_parcel(&mut p).unwrap();
        assert_eq!(p.data_avail(), 0);
        assert_eq!((j.id, j.constraint_flags, j.is_persisted, j.priority, j.initial_backoff_millis), (7, 3, true, 300, 30_000));
        assert_eq!(j.service, ComponentName::new("com.example.app", "com.example.app.Work"));
        assert_eq!(j.debug_tags, vec!["tag".to_string()]);
        assert_eq!(network_type(j.network_request.as_ref()), 0);
        let mut out = Parcel::new();
        j.write_to_parcel(&mut out);
        assert_eq!(out.data(), &bytes[..], "the exact bytes the app wrote come back");
    }

    #[test]
    fn job_work_item_and_parameters_layout() {
        let w = JobWorkItem { intent: None, extras: None, delivery_count: 1, work_id: 5, ..Default::default() };
        let mut p = Parcel::new();
        w.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(JobWorkItem::read_from_parcel(&mut p).unwrap(), w);
        let params = JobParameters {
            job_id: 7,
            namespace: None,
            extras: None,
            transient_extras: None,
            clip_data: None,
            callback: None,
            override_deadline_expired: false,
            is_expedited: false,
            is_user_initiated: false,
            triggered_content_uris: vec![],
            triggered_content_authorities: vec![],
            network: None,
            stop_reason: 0,
            internal_stop_reason: -1,
            debug_stop_reason: None,
        };
        let mut p = Parcel::new();
        params.write_to_parcel(&mut p);
        let head: Vec<u8> = [7i32.to_le_bytes(), (-1i32).to_le_bytes(), (-1i32).to_le_bytes(), (-1i32).to_le_bytes(), 0i32.to_le_bytes()].concat();
        assert_eq!(&p.data()[..head.len()], &head[..], "jobId, namespace null, extras null, transient null, no clip");
    }
}
