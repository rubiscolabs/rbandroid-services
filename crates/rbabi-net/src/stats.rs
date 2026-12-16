//! `NetworkStats`, `NetworkStatsHistory`, `NetworkTemplate`, `DataUsageRequest` (framework-t `*.java` `writeToParcel`),
//! `StatsResult` and `TrafficStatsRateLimitCacheConfig` (structured AIDL parcelables, `framework-t/.../netstats/*.aidl`).

use rbabi_intent::NamedParcelable;
use rbbinder::status::*;
use rbbinder::{PResult, Parcel, Parcelable};

use crate::util::*;

/// One row of a `NetworkStats` (metered / roaming / defaultNetwork are `ALL` = -1).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatsRow {
    pub iface: String,
    pub uid: i32,
    pub set: i32,
    pub tag: i32,
    pub rx_bytes: i64,
    pub rx_packets: i64,
    pub tx_bytes: i64,
    pub tx_packets: i64,
    pub operations: i64,
}

/// `android.net.NetworkStats.writeToParcel`: long elapsedRealtime, int size, int capacity, String[] iface, int[] uid, set, tag,
/// metered, roaming, defaultNetwork, long[] rxBytes, rxPackets, txBytes, txPackets, operations (arrays of `capacity` length).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkStats {
    pub elapsed_realtime: i64,
    pub rows: Vec<StatsRow>,
}

impl Parcelable for NetworkStats {
    fn write_to_parcel(&self, p: &mut Parcel) {
        let n = self.rows.len();
        p.write_i64(self.elapsed_realtime);
        p.write_i32(n as i32);
        p.write_i32(n as i32);
        let ifs: Vec<Option<String>> = self.rows.iter().map(|r| Some(r.iface.clone())).collect();
        p.write_string_array(Some(&ifs));
        let ints = |f: &dyn Fn(&StatsRow) -> i32| -> Vec<i32> { self.rows.iter().map(f).collect() };
        p.write_i32_array(Some(&ints(&|r| r.uid)));
        p.write_i32_array(Some(&ints(&|r| r.set)));
        p.write_i32_array(Some(&ints(&|r| r.tag)));
        for _ in 0..3 {
            p.write_i32_array(Some(&vec![-1; n])); // metered, roaming, defaultNetwork = ALL
        }
        for f in [&(|r: &StatsRow| r.rx_bytes) as &dyn Fn(&StatsRow) -> i64, &|r| r.rx_packets, &|r| r.tx_bytes, &|r| r.tx_packets, &|r| r.operations] {
            p.write_i64_array(Some(&self.rows.iter().map(f).collect::<Vec<_>>()));
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let elapsed_realtime = p.read_i64()?;
        let size = p.read_i32()?;
        let _cap = p.read_i32()?;
        let ifs = p.read_string_array()?.unwrap_or_default();
        let uid = p.read_i32_array()?.unwrap_or_default();
        let set = p.read_i32_array()?.unwrap_or_default();
        let tag = p.read_i32_array()?.unwrap_or_default();
        for _ in 0..3 {
            p.read_i32_array()?;
        }
        let mut l = Vec::new();
        for _ in 0..5 {
            l.push(p.read_i64_array()?.unwrap_or_default());
        }
        if size < 0 || size as usize > ifs.len() {
            return Err(BAD_VALUE);
        }
        let g = |v: &Vec<i64>, i: usize| v.get(i).copied().unwrap_or(0);
        let rows = (0..size as usize)
            .map(|i| StatsRow {
                iface: ifs[i].clone().unwrap_or_default(),
                uid: uid.get(i).copied().unwrap_or(0),
                set: set.get(i).copied().unwrap_or(0),
                tag: tag.get(i).copied().unwrap_or(0),
                rx_bytes: g(&l[0], i),
                rx_packets: g(&l[1], i),
                tx_bytes: g(&l[2], i),
                tx_packets: g(&l[3], i),
                operations: g(&l[4], i),
            })
            .collect();
        Ok(NetworkStats { elapsed_realtime, rows })
    }
}
impl NamedParcelable for NetworkStats {
    const CLASS_NAME: &'static str = "android.net.NetworkStats";
}

/// `NetworkStatsHistory.writeToParcel`: long bucketDuration, then 7 long arrays (bucketStart, activeTime, rxBytes, rxPackets,
/// txBytes, txPackets, operations; each int count + longs), long totalBytes. Only the empty history is produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkStatsHistory {
    pub bucket_duration: i64,
}

impl Parcelable for NetworkStatsHistory {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i64(self.bucket_duration);
        for _ in 0..7 {
            p.write_i32(0);
        }
        p.write_i64(0);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let bucket_duration = p.read_i64()?;
        for _ in 0..7 {
            let n = p.read_i32()?;
            if n < 0 || n as usize * 8 > p.data_avail() {
                return Err(BAD_VALUE);
            }
            for _ in 0..n {
                p.read_i64()?;
            }
        }
        let _total = p.read_i64()?;
        Ok(NetworkStatsHistory { bucket_duration })
    }
}
impl NamedParcelable for NetworkStatsHistory {
    const CLASS_NAME: &'static str = "android.net.NetworkStatsHistory";
}

/// `NetworkTemplate.writeToParcel`: int matchRule, String[] subscriberIds, String[] wifiNetworkKeys, int metered, int roaming,
/// int defaultNetwork, int ratType, int oemManaged, long transportTypesBits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkTemplate {
    pub match_rule: i32,
    pub subscriber_ids: Vec<String>,
    pub wifi_network_keys: Vec<String>,
    pub metered: i32,
    pub roaming: i32,
    pub default_network: i32,
    pub rat_type: i32,
    pub oem_managed: i32,
    pub transport_types_bits: i64,
}

fn sarr(p: &mut Parcel, v: &[String]) {
    let o: Vec<Option<String>> = v.iter().cloned().map(Some).collect();
    p.write_string_array(Some(&o));
}

impl Parcelable for NetworkTemplate {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.match_rule);
        sarr(p, &self.subscriber_ids);
        sarr(p, &self.wifi_network_keys);
        for v in [self.metered, self.roaming, self.default_network, self.rat_type, self.oem_managed] {
            p.write_i32(v);
        }
        p.write_i64(self.transport_types_bits);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let match_rule = p.read_i32()?;
        let f = |x: Option<Vec<Option<String>>>| x.unwrap_or_default().into_iter().flatten().collect::<Vec<_>>();
        let subscriber_ids = f(p.read_string_array()?);
        let wifi_network_keys = f(p.read_string_array()?);
        Ok(NetworkTemplate {
            match_rule,
            subscriber_ids,
            wifi_network_keys,
            metered: p.read_i32()?,
            roaming: p.read_i32()?,
            default_network: p.read_i32()?,
            rat_type: p.read_i32()?,
            oem_managed: p.read_i32()?,
            transport_types_bits: p.read_i64()?,
        })
    }
}
impl NamedParcelable for NetworkTemplate {
    const CLASS_NAME: &'static str = "android.net.NetworkTemplate";
}

/// `DataUsageRequest.writeToParcel`: int requestId, `writeParcelable(template)`, long thresholdInBytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataUsageRequest {
    pub request_id: i32,
    pub template: Option<NetworkTemplate>,
    pub threshold_in_bytes: i64,
}

impl Parcelable for DataUsageRequest {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.request_id);
        write_parcelable(p, self.template.as_ref());
        p.write_i64(self.threshold_in_bytes);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(DataUsageRequest { request_id: p.read_i32()?, template: read_parcelable(p)?, threshold_in_bytes: p.read_i64()? })
    }
}
impl NamedParcelable for DataUsageRequest {
    const CLASS_NAME: &'static str = "android.net.DataUsageRequest";
}

/// `android.net.netstats.StatsResult` (structured AIDL: int size, 4 longs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatsResult {
    pub rx_bytes: i64,
    pub rx_packets: i64,
    pub tx_bytes: i64,
    pub tx_packets: i64,
}

impl Parcelable for StatsResult {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(4 + 32);
        for v in [self.rx_bytes, self.rx_packets, self.tx_bytes, self.tx_packets] {
            p.write_i64(v);
        }
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let start = p.data_position();
        let size = p.read_i32()?;
        let r = StatsResult { rx_bytes: p.read_i64()?, rx_packets: p.read_i64()?, tx_bytes: p.read_i64()?, tx_packets: p.read_i64()? };
        p.set_data_position(start + size.max(4) as usize)?;
        Ok(r)
    }
}

/// `android.net.netstats.TrafficStatsRateLimitCacheConfig` (structured AIDL: int size, boolean, int, int).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TrafficStatsRateLimitCacheConfig {
    pub is_cache_enabled: bool,
    pub expiry_duration_ms: i32,
    pub max_entries: i32,
}

impl Parcelable for TrafficStatsRateLimitCacheConfig {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(16);
        p.write_bool(self.is_cache_enabled);
        p.write_i32(self.expiry_duration_ms);
        p.write_i32(self.max_entries);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        let start = p.data_position();
        let size = p.read_i32()?;
        let r = TrafficStatsRateLimitCacheConfig { is_cache_enabled: p.read_bool()?, expiry_duration_ms: p.read_i32()?, max_entries: p.read_i32()? };
        p.set_data_position(start + size.max(4) as usize)?;
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testutil::B;

    fn bytes<T: Parcelable>(v: &T) -> Vec<u8> {
        let mut p = Parcel::new();
        v.write_to_parcel(&mut p);
        p.data().to_vec()
    }

    #[test]
    fn empty_network_stats_golden() {
        // elapsed, size 0, capacity 0, 6 empty int arrays + String[] (count 0), 5 empty long arrays
        let want = B::default().l(7).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).i(0).done();
        assert_eq!(bytes(&NetworkStats { elapsed_realtime: 7, rows: vec![] }), want);
    }

    #[test]
    fn network_stats_rows_roundtrip() {
        let s = NetworkStats { elapsed_realtime: 1, rows: vec![StatsRow { iface: "all".into(), uid: 10050, rx_bytes: 5, tx_packets: 2, ..Default::default() }] };
        let mut p = Parcel::new();
        s.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(NetworkStats::read_from_parcel(&mut p).unwrap(), s);
        assert_eq!(p.data_avail(), 0);
    }

    #[test]
    fn history_template_request_structured() {
        let h = NetworkStatsHistory { bucket_duration: 3_600_000 };
        assert_eq!(bytes(&h), B::default().l(3_600_000).i(0).i(0).i(0).i(0).i(0).i(0).i(0).l(0).done());
        let t = NetworkTemplate { match_rule: 4, subscriber_ids: vec![], wifi_network_keys: vec!["k".into()], metered: -1, roaming: -1, default_network: -1, rat_type: -1, oem_managed: -1, transport_types_bits: 0 };
        let mut p = Parcel::new();
        t.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(NetworkTemplate::read_from_parcel(&mut p).unwrap(), t);
        let r = DataUsageRequest { request_id: 3, template: Some(t.clone()), threshold_in_bytes: 1 << 20 };
        let mut p = Parcel::new();
        r.write_to_parcel(&mut p);
        p.rewind();
        assert_eq!(DataUsageRequest::read_from_parcel(&mut p).unwrap(), r);
        assert_eq!(bytes(&StatsResult::default()), B::default().i(36).l(0).l(0).l(0).l(0).done());
        assert_eq!(bytes(&TrafficStatsRateLimitCacheConfig::default()), B::default().i(16).i(0).i(0).i(0).done());
    }
}
