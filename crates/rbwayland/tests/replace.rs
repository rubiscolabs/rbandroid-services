//! A window of an activity that is replaced (a navigation, a relaunch) is never empty on the wire: the old layer's subsurface keeps its
//! buffer while the new layer has none, and the swap (old one unmapped, new one mapped) reaches the compositor in ONE commit of the toplevel
//! (the subsurfaces are synchronized: their state applies atomically with the parent's).

mod support;

use rbsf::host::Host;
use support::harness::*;
use support::*;

fn ab24() -> u32 {
    fourcc(b"AB24")
}

fn mapped(v: &View, parent: u32) -> usize {
    v.subs_of(parent).iter().filter(|s| s.buffer.is_some()).count()
}

#[test]
fn replacing_a_layer_never_shows_an_empty_window_and_swaps_in_one_commit() {
    let mut e = Env::new(Opts::default());
    let a = gbuf(0xa1, 100, 200, ab24(), Backing::Dmabuf);
    let b = gbuf(0xb1, 100, 200, ab24(), Backing::Dmabuf);
    e.open_window(7, &a);
    let v = e.wait_mapped();
    let top = v.top().surface;
    assert_eq!(mapped(&v, top), 1);

    // the replacement exists but has nothing to show yet (rbsf: created, no buffer): the old picture stays
    let mut nb = layer(3, 1, 7, &b, 1, 0.0, 0.0);
    nb.buffer = None;
    nb.visible = false;
    e.commit(vec![nb], None, vec![]);
    e.settle();
    let v = e.fake.view();
    assert_eq!(mapped(&v, top), 1, "the old layer is still mapped while the new one has no buffer");
    assert!(v.errors.is_empty(), "{:?}", v.errors);

    // the new layer's first buffer and the old layer's hide are one rbsf commit: one commit of the toplevel, A out and B in together
    let before = e.handle.stats().wayland_commits;
    e.host.apply(import(3, &b, 1));
    let mut old = layer(2, 1, 7, &a, 1, 0.0, 0.0);
    old.visible = false;
    e.commit(vec![layer(3, 1, 7, &b, 1, 0.0, 0.0), old], Some(vec![3]), vec![]);
    e.settle();
    let v = e.fake.wait_ok("B mapped", |v| mapped(v, top) == 1 && v.subs_of(top).iter().any(|s| s.buffer.is_some() && s.dst == Some((100, 200))));
    let after = e.handle.stats().wayland_commits;
    assert!(after - before <= 3, "one commit of the toplevel for the swap (plus the subsurface commits it carries): {}", after - before);
    // at no moment between the two did the window have zero mapped layers: the fake applies synchronized state only at the parent's commit
    assert!(v.errors.is_empty(), "{:?}", v.errors);
    assert!(v.log.iter().all(|l| !l.contains("empty window")), "{:?}", v.log);
}
