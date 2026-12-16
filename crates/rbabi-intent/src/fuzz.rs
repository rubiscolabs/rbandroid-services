//! Robustness tests: no reader of this crate may panic, loop forever or allocate wildly on hostile bytes.

use rbbinder::{Parcel, Parcelable};

use crate::*;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn all_readers(bytes: &[u8]) {
    let mk = || Parcel::from_bytes(bytes.to_vec());
    let _ = Value::read(&mut mk());
    let _ = Intent::read_from_parcel(&mut mk());
    let _ = IntentFilter::read_from_parcel(&mut mk());
    let _ = ClipData::read_from_parcel(&mut mk());
    let _ = ClipDescription::read_from_parcel(&mut mk());
    let _ = Uri::read_nullable(&mut mk());
    let _ = PatternMatcher::read_from_parcel(&mut mk());
    let _ = ComponentName::read_from_parcel(&mut mk());
    let _ = ParceledListSlice::<UserHandle>::read_from_parcel(&mut mk());
    let _ = StringParceledListSlice::read_from_parcel(&mut mk());
    let _ = small::read_sparse_array(&mut mk());
    let _ = small::read_array_map(&mut mk());
    if let Ok(Some(b)) = Bundle::read_nullable(&mut mk()) {
        let _ = b.map();
        let _ = b.to_wire();
        let _ = b.clone().map_mut();
    }
    let _ = Bundle::from_wire(bytes.to_vec());
}

fn valid_samples() -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = Intent::with_action_and_data(consts::ACTION_VIEW, Uri::parse("https://a/b?c#d"));
    i.add_category("c1").add_category("c2");
    i.extras_mut().put_string("k", "v").put_int_array("ia", vec![1, 2, 3]);
    i.clip_data = Some(ClipData::new_plain_text("l", "t"));
    i.selector = Some(Box::new(Intent::with_action("s")));
    let mut p = Parcel::new();
    i.write_to_parcel(&mut p);
    out.push(p.data().to_vec());
    let mut f = IntentFilter::with_action(consts::ACTION_VIEW);
    f.add_data_scheme("http");
    f.add_data_authority("h", Some("80")).unwrap();
    f.add_data_path("/a.*", pattern::PATTERN_ADVANCED_GLOB).unwrap();
    f.add_data_type("image/*").unwrap();
    let mut p = Parcel::new();
    f.write_to_parcel(&mut p);
    out.push(p.data().to_vec());
    let mut b = Bundle::new();
    b.put_string("a", "b").put_bundle("n", {
        let mut x = Bundle::new();
        x.put_long("l", 1);
        x
    });
    b.put("list", Value::List(vec![Value::Int(1), Value::String("x".into()), Value::Null]));
    b.put("m", Value::Map(vec![(Value::Int(1), Value::Int(2))]));
    b.put_parcelable_value("p", ParcelableValue::from_bytes("x.Y", vec![0; 8]).unwrap());
    let mut p = Parcel::new();
    b.write_to_parcel(&mut p);
    out.push(p.data().to_vec());
    let mut p = Parcel::new();
    Value::SparseArray(vec![(1, Value::Int(2))]).write(&mut p);
    out.push(p.data().to_vec());
    out
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng(0x1234_5678_9abc_def1);
    for _ in 0..4000 {
        let n = rng.below(200);
        let bytes: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        all_readers(&bytes);
    }
}

#[test]
fn small_integers_never_panic() {
    // words drawn from a tiny alphabet reach the interesting branches (tags, counts, markers) much more often
    let mut rng = Rng(77);
    let alphabet: [i32; 14] = [0, 1, 2, 3, 4, -1, 5, 8, 12, 16, 0x4C44_4E42, i32::MAX, 100, 25];
    for _ in 0..20000 {
        let n = rng.below(40);
        let mut bytes = Vec::new();
        for _ in 0..n {
            bytes.extend_from_slice(&alphabet[rng.below(alphabet.len())].to_le_bytes());
        }
        all_readers(&bytes);
    }
}

#[test]
fn mutated_valid_encodings_never_panic() {
    let mut rng = Rng(42);
    for s in valid_samples() {
        for _ in 0..3000 {
            let mut b = s.clone();
            for _ in 0..1 + rng.below(4) {
                let i = rng.below(b.len());
                b[i] = rng.next() as u8;
            }
            if rng.below(4) == 0 {
                b.truncate(rng.below(b.len()));
            }
            all_readers(&b);
        }
    }
}

#[test]
fn valid_samples_decode_fully() {
    // sanity: the unmutated samples are accepted by their own readers
    let s = valid_samples();
    assert!(Intent::read_from_parcel(&mut Parcel::from_bytes(s[0].clone())).is_ok());
    assert!(IntentFilter::read_from_parcel(&mut Parcel::from_bytes(s[1].clone())).is_ok());
    assert!(Bundle::read_from_parcel(&mut Parcel::from_bytes(s[2].clone())).unwrap().map().is_ok());
    assert!(Value::read(&mut Parcel::from_bytes(s[3].clone())).is_ok());
}
