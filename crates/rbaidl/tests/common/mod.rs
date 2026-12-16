//! Shared by the generated-code tests: a hand-written parcelable (mapped by test.cfg), an implementation of
//! `test.IEverything`, a recording callback and a tiny independent parcel builder for golden vectors.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use rbbinder::{PResult, Parcel, Parcelable, SpIBinder, Status};

use crate::r#gen::test::i_callback::{CallbackStub, ICallback};
use crate::r#gen::test::i_everything::IEverything;
use crate::r#gen::test::point::Point;
use crate::r#gen::test::shape::Shape;

/// `test.Rect`: a Java-implemented parcelable (four ints, no size prefix), mapped in test.cfg.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Parcelable for Rect {
    fn write_to_parcel(&self, p: &mut Parcel) {
        p.write_i32(self.left);
        p.write_i32(self.top);
        p.write_i32(self.right);
        p.write_i32(self.bottom);
    }
    fn read_from_parcel(p: &mut Parcel) -> PResult<Self> {
        Ok(Rect { left: p.read_i32()?, top: p.read_i32()?, right: p.read_i32()?, bottom: p.read_i32()? })
    }
}

/// An independent builder of parcel bytes (it does not use rbbinder's writers), for golden vectors.
#[derive(Default)]
pub struct W(pub Vec<u8>);

impl W {
    pub fn new() -> W {
        W(Vec::new())
    }
    pub fn i(mut self, v: i32) -> W {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn l(mut self, v: i64) -> W {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub fn raw(mut self, b: &[u8]) -> W {
        self.0.extend_from_slice(b);
        while self.0.len() % 4 != 0 {
            self.0.push(0);
        }
        self
    }
    /// A String16: int32 length in UTF-16 units, the units, a NUL unit, padded to 4 bytes.
    pub fn s16(self, s: &str) -> W {
        let units: Vec<u16> = s.encode_utf16().collect();
        let mut b = Vec::new();
        for u in &units {
            b.extend_from_slice(&u.to_le_bytes());
        }
        b.extend_from_slice(&[0, 0]);
        self.i(units.len() as i32).raw(&b)
    }
    /// The header of a request: strict mode policy, work source, 'SYST', the descriptor.
    pub fn token(self, descriptor: &str) -> W {
        self.i(i32::MIN).i(-1).i(0x5359_5354).s16(descriptor)
    }
    pub fn done(self) -> Vec<u8> {
        self.0
    }
}

/// The implementation under test.
#[derive(Default)]
pub struct Everything {
    pub pings: Mutex<Vec<i32>>,
    pub ping_strings: Mutex<Vec<(String, Point)>>,
}

impl IEverything for Everything {
    fn nothing(&self) -> rbbinder::Result<()> {
        Ok(())
    }
    fn negate(&self, b: bool) -> rbbinder::Result<bool> {
        Ok(!b)
    }
    fn add_byte(&self, a: i8, b: i8) -> rbbinder::Result<i8> {
        Ok(a.wrapping_add(b))
    }
    fn next_char(&self, c: u16) -> rbbinder::Result<u16> {
        Ok(c + 1)
    }
    fn add_int(&self, a: i32, b: i32) -> rbbinder::Result<i32> {
        Ok(a.wrapping_add(b))
    }
    fn add_long(&self, a: i64, b: i64) -> rbbinder::Result<i64> {
        Ok(a.wrapping_add(b))
    }
    fn half_float(&self, f: f32) -> rbbinder::Result<f32> {
        Ok(f / 2.0)
    }
    fn double_double(&self, d: f64) -> rbbinder::Result<f64> {
        Ok(d * 2.0)
    }
    fn echo_string(&self, s: &str) -> rbbinder::Result<String> {
        Ok(s.to_string())
    }
    fn echo_nullable_string(&self, s: Option<&str>) -> rbbinder::Result<Option<String>> {
        Ok(s.map(String::from))
    }
    fn echo_char_sequence(&self, cs: &str) -> rbbinder::Result<String> {
        Ok(cs.to_string())
    }
    fn echo_nullable_char_sequence(&self, cs: Option<&str>) -> rbbinder::Result<Option<String>> {
        Ok(cs.map(String::from))
    }
    fn echo_bytes(&self, b: &[u8]) -> rbbinder::Result<Vec<u8>> {
        Ok(b.to_vec())
    }
    fn echo_nullable_ints(&self, v: Option<&[i32]>) -> rbbinder::Result<Option<Vec<i32>>> {
        Ok(v.map(|v| v.to_vec()))
    }
    fn echo_longs(&self, v: &[i64]) -> rbbinder::Result<Vec<i64>> {
        Ok(v.to_vec())
    }
    fn echo_bools(&self, v: &[bool]) -> rbbinder::Result<Vec<bool>> {
        Ok(v.to_vec())
    }
    fn echo_chars(&self, v: &[u16]) -> rbbinder::Result<Vec<u16>> {
        Ok(v.to_vec())
    }
    fn echo_floats(&self, v: &[f32]) -> rbbinder::Result<Vec<f32>> {
        Ok(v.to_vec())
    }
    fn echo_doubles(&self, v: &[f64]) -> rbbinder::Result<Vec<f64>> {
        Ok(v.to_vec())
    }
    fn echo_strings(&self, v: &[String]) -> rbbinder::Result<Vec<String>> {
        Ok(v.to_vec())
    }
    fn echo_string_list(&self, v: &[String]) -> rbbinder::Result<Vec<String>> {
        Ok(v.to_vec())
    }
    fn echo_nullable_string_list(&self, v: Option<&[String]>) -> rbbinder::Result<Option<Vec<String>>> {
        Ok(v.map(|v| v.to_vec()))
    }
    fn echo_string_map(&self, m: &BTreeMap<String, String>) -> rbbinder::Result<BTreeMap<String, String>> {
        Ok(m.clone())
    }
    fn echo_point(&self, p: &Point) -> rbbinder::Result<Point> {
        Ok(p.clone())
    }
    fn echo_nullable_point(&self, p: Option<&Point>) -> rbbinder::Result<Option<Point>> {
        Ok(p.cloned())
    }
    fn echo_points(&self, p: &[Point]) -> rbbinder::Result<Vec<Point>> {
        Ok(p.to_vec())
    }
    fn echo_point_list(&self, p: &[Point]) -> rbbinder::Result<Vec<Point>> {
        Ok(p.to_vec())
    }
    fn echo_color(&self, c: crate::r#gen::test::color::Color) -> rbbinder::Result<crate::r#gen::test::color::Color> {
        Ok(c)
    }
    fn echo_small(&self, s: crate::r#gen::test::small::Small) -> rbbinder::Result<crate::r#gen::test::small::Small> {
        Ok(s)
    }
    fn echo_big(&self, b: crate::r#gen::test::big::Big) -> rbbinder::Result<crate::r#gen::test::big::Big> {
        Ok(b)
    }
    fn echo_colors(&self, c: &[crate::r#gen::test::color::Color]) -> rbbinder::Result<Vec<crate::r#gen::test::color::Color>> {
        Ok(c.to_vec())
    }
    fn echo_smalls(&self, s: &[crate::r#gen::test::small::Small]) -> rbbinder::Result<Vec<crate::r#gen::test::small::Small>> {
        Ok(s.to_vec())
    }
    fn echo_bigs(&self, b: &[crate::r#gen::test::big::Big]) -> rbbinder::Result<Vec<crate::r#gen::test::big::Big>> {
        Ok(b.to_vec())
    }
    fn echo_point_map(&self, m: &BTreeMap<String, Point>) -> rbbinder::Result<BTreeMap<String, Point>> {
        Ok(m.clone())
    }
    fn echo_binder_map(&self, m: &BTreeMap<String, SpIBinder>) -> rbbinder::Result<BTreeMap<String, SpIBinder>> {
        Ok(m.clone())
    }
    fn upper_all(&self, v: &mut Vec<String>) -> rbbinder::Result<()> {
        for s in v.iter_mut() {
            *s = s.to_uppercase();
        }
        Ok(())
    }
    fn fill_points(&self, p: &mut Vec<Point>, l: &mut Vec<Point>) -> rbbinder::Result<()> {
        for (i, pt) in p.iter_mut().enumerate() {
            pt.x = i as i32 * 10;
        }
        l.push(Point { x: 99, ..Point::default() });
        Ok(())
    }
    fn echo_shape(&self, s: &Shape) -> rbbinder::Result<Shape> {
        Ok(s.clone())
    }
    fn echo_rect(&self, r: &Rect) -> rbbinder::Result<Rect> {
        Ok(r.clone())
    }
    fn echo_bundle(&self, b: &rbaidl::rt::Bundle) -> rbbinder::Result<rbaidl::rt::Bundle> {
        Ok(b.clone())
    }
    fn echo_binder(&self, b: &SpIBinder) -> rbbinder::Result<SpIBinder> {
        Ok(b.clone())
    }
    fn echo_nullable_binder(&self, b: Option<&SpIBinder>) -> rbbinder::Result<Option<SpIBinder>> {
        Ok(b.cloned())
    }
    fn echo_callback(&self, c: &SpIBinder) -> rbbinder::Result<SpIBinder> {
        Ok(c.clone())
    }
    fn echo_binders(&self, b: &[SpIBinder]) -> rbbinder::Result<Vec<SpIBinder>> {
        Ok(b.to_vec())
    }
    fn echo_binder_array(&self, b: &[SpIBinder]) -> rbbinder::Result<Vec<SpIBinder>> {
        Ok(b.to_vec())
    }
    fn echo_pfd(&self, f: &std::os::fd::OwnedFd) -> rbbinder::Result<std::os::fd::OwnedFd> {
        f.try_clone().map_err(|_| Status::illegal_state("dup"))
    }
    fn echo_fd(&self, f: &std::os::fd::OwnedFd) -> rbbinder::Result<std::os::fd::OwnedFd> {
        f.try_clone().map_err(|_| Status::illegal_state("dup"))
    }
    fn fill_out(
        &self,
        p: &mut Point,
        arr: &mut Vec<i32>,
        l: &mut Vec<String>,
        m: &mut BTreeMap<String, String>,
        n: i32,
    ) -> rbbinder::Result<()> {
        *p = Point { x: n, y: -n, label: "filled".into(), ..Point::default() };
        for (i, a) in arr.iter_mut().enumerate() {
            *a = (i as i32 + 1) * n;
        }
        l.push("a".into());
        l.push("b".into());
        m.insert("k".into(), "v".into());
        Ok(())
    }
    fn double_in_out(&self, p: &mut Point, arr: &mut Vec<i32>, l: &mut Vec<String>) -> rbbinder::Result<()> {
        p.x *= 2;
        for a in arr.iter_mut() {
            *a *= 2;
        }
        l.push("added".into());
        Ok(())
    }
    fn maybe_in_out(&self, p: &mut Option<Point>) -> rbbinder::Result<Option<Point>> {
        let ret = p.clone();
        match p {
            None => *p = Some(Point { x: 1, ..Point::default() }),
            Some(pt) => pt.x += 1,
        }
        Ok(ret)
    }
    fn sum_all(&self, a: i32, s: &str, l: i64, v: &[i32]) -> rbbinder::Result<i32> {
        Ok(a + s.len() as i32 + l as i32 + v.iter().sum::<i32>())
    }
    fn fail(&self, kind: i32) -> rbbinder::Result<()> {
        match kind {
            0 => Ok(()),
            1 => Err(Status::illegal_argument("bad argument")),
            2 => Err(Status::security("no way")),
            3 => Err(Status::service_specific(42, "service says no")),
            4 => Err(Status::illegal_state("not now")),
            5 => Err(Status::null_pointer("null!")),
            6 => Err(Status::unsupported("nope")),
            _ => Err(Status::Transport(rbbinder::status::DEAD_OBJECT)),
        }
    }
    fn fail_service(&self) -> rbbinder::Result<i32> {
        Err(Status::service_specific(-7, ""))
    }
    fn call_back(&self, cb: &SpIBinder, code: i32) -> rbbinder::Result<()> {
        let proxy = crate::r#gen::test::i_callback::CallbackProxy::new(cb.clone());
        proxy.on_event(code, "hello")?;
        proxy.on_binder(cb)
    }
    fn ping(&self, x: i32) -> rbbinder::Result<()> {
        self.pings.lock().unwrap().push(x);
        Ok(())
    }
    fn ping_string(&self, s: &str, p: &Point) -> rbbinder::Result<()> {
        self.ping_strings.lock().unwrap().push((s.to_string(), p.clone()));
        Ok(())
    }
    fn null_in(&self, b: Option<&SpIBinder>, p: Option<&Point>, q: &Point) -> rbbinder::Result<i32> {
        Ok(b.is_some() as i32 + p.is_some() as i32 * 10 + q.x * 100)
    }
    fn null_ret(&self, kind: i32) -> rbbinder::Result<Option<Point>> {
        Ok(if kind == 0 { None } else { Some(Point::default()) })
    }
    fn after_unsupported(&self, x: i32) -> rbbinder::Result<i32> {
        Ok(x + 1)
    }
}

/// A callback that records what it is told.
#[derive(Clone, Default)]
pub struct Recorder {
    pub events: Arc<Mutex<Vec<(i32, String)>>>,
    pub binders: Arc<Mutex<Vec<SpIBinder>>>,
}

impl ICallback for Recorder {
    fn on_event(&self, code: i32, what: &str) -> rbbinder::Result<()> {
        self.events.lock().unwrap().push((code, what.to_string()));
        Ok(())
    }
    fn on_binder(&self, b: &SpIBinder) -> rbbinder::Result<()> {
        self.binders.lock().unwrap().push(b.clone());
        Ok(())
    }
}

impl Recorder {
    pub fn binder(&self) -> SpIBinder {
        CallbackStub::new(self.clone()).into_binder()
    }
}
