//! The wire form of what the shell's safe area does to an app: the `InsetsState` of a relayout reply (and its bytes), `DisplayInfo`
//! with cutout / rounded corners / display shape, for the OnePlus 6T profile at rotation 0 and 90 (docs/core/rbwm.md 9).
mod common;
use common::*;
use rbabi_window::insets::{insets_type, InsetsState as WInsetsState};
use rbabi_window::session::view_visibility;
use rbbinder::parcelable::write_typed_object;
use rbbinder::{Parcel, Parcelable};
use rbwm::ShellInsetsSpec;

fn source<'a>(s: &'a WInsetsState, id: i32) -> &'a rbabi_window::insets::InsetsSource {
    s.sources.iter().find(|x| x.id == id).unwrap_or_else(|| panic!("source {id} missing in {:?}", s.sources.iter().map(|x| x.id).collect::<Vec<_>>()))
}

#[test]
fn the_relayout_reply_carries_the_phone_profile_and_follows_a_rotation() {
    let rig = Rig::new();
    rig.svc.with_wm(|wm| wm.set_shell_insets(Some(ShellInsetsSpec::phone())));
    let tok = rig.fullscreen_task(10, APP_UID);
    let c = Client::connect(&rig, APP_UID, APP_PID);
    let (win, _fw) = FakeWindow::new();
    let attrs = c.activity_attrs(&tok, "Main");
    assert!(c.add(&win, &attrs, 0, 0x1f7).unwrap().code >= 0);
    let rl = c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 2, 0).unwrap();
    let st = &rl.result.as_ref().unwrap().insets_state;
    let rect = |l, t, r, b| rbabi_base::Rect::new(l, t, r, b);
    // ids = createId(0, index, type): status 0, navigation 1, systemGestures 4 (+ index 1 / 2 for the side strips), mandatory 5, tappable 6, cutouts 7 (+ index << 5)
    assert_eq!(source(st, 0).frame, rect(0, 0, 1080, 88));
    assert_eq!(source(st, 1).frame, rect(0, 2284, 1080, 2340));
    assert_eq!(source(st, 4).frame, rect(0, 2284, 1080, 2340));
    assert_eq!(source(st, (1 << 5) + 4).frame, rect(0, 0, 45, 2340));
    assert_eq!(source(st, (2 << 5) + 4).frame, rect(1035, 0, 1080, 2340));
    assert_eq!(source(st, 5).frame, rect(0, 2284, 1080, 2340));
    assert_eq!(source(st, 6).frame, rect(0, 0, 1080, 88));
    assert_eq!(source(st, (1 << 5) + 7).frame, rect(0, 0, 1080, 80), "cutout (top)");
    assert!(source(st, 0).visible && source(st, 1).visible);
    match &st.display_cutout {
        rbabi_window::insets::CutoutParcel::Cutout(c) => {
            assert_eq!(c.safe_insets, rect(0, 80, 0, 0));
            assert_eq!(c.bounds[1], rect(459, 0, 621, 80), "BOUNDS_POSITION_TOP");
            assert_eq!(c.bounds[0], rect(0, 0, 0, 0));
        }
        o => panic!("{o:?}"),
    }
    let rc = st.rounded_corners.as_ref().unwrap();
    assert_eq!((rc.corners[0].radius, rc.corners[0].center.x, rc.corners[0].center.y), (50, 50, 50));
    assert_eq!((rc.corners[2].radius, rc.corners[2].center.x, rc.corners[2].center.y), (50, 1030, 2290));
    let shape = st.display_shape.as_ref().unwrap();
    assert!(shape.spec.starts_with("M0,50 A50,50 0 0 1 50,0 L1030,0"), "{}", shape.spec);
    assert_eq!((shape.display_width, shape.display_height, shape.rotation), (1080, 2340, 0));
    // the bytes: the typed object is what `InsetsState.readFromParcel` reads back, and re-encoding it is stable
    let mut p = Parcel::new();
    write_typed_object(&mut p, Some(st));
    let mut back = Parcel::from_bytes(p.data().to_vec());
    let again = <WInsetsState as Parcelable>::read_from_parcel(&mut { back.read_i32().unwrap(); back }).unwrap();
    assert_eq!(&again, st);

    // the phone is turned: the app is told through its window callback; the next relayout carries the rotated state
    rig.svc.with_wm(|wm| wm.set_display_rotation(0, 1).unwrap());
    let rl = c.relayout(&win, Some(&attrs), -1, -1, view_visibility::VISIBLE, 0, 3, 0).unwrap();
    let st = &rl.result.as_ref().unwrap().insets_state;
    assert_eq!(st.display_frame, rect(0, 0, 2340, 1080));
    assert_eq!(source(st, 0).frame, rect(0, 0, 2340, 70), "status bar: the shell's minimum 28 lp, the notch left it");
    assert_eq!(source(st, 1).frame, rect(0, 1024, 2340, 1080), "the handle's band stays at the bottom");
    assert_eq!(source(st, 7).frame, rect(0, 0, 80, 1080), "cutout (left)");
    match &st.display_cutout {
        rbabi_window::insets::CutoutParcel::Cutout(c) => {
            assert_eq!(c.safe_insets, rect(80, 0, 0, 0));
            assert_eq!(c.bounds[0], rect(0, 459, 80, 621), "BOUNDS_POSITION_LEFT");
        }
        o => panic!("{o:?}"),
    }
    assert_eq!(st.display_shape.as_ref().unwrap().rotation, 1);
    let _ = insets_type::STATUS_BARS;
}
