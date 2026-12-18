//! `rbwl-inject`: a TEST tool that drives a PRIVATE headless compositor (sway / labwc with `WLR_BACKENDS=headless`) with a persistent
//! virtual pointer + virtual keyboard (wlr-virtual-pointer, virtual-keyboard) so a seat has pointer and keyboard capabilities and
//! synthetic input reaches the clients. Never point it at a session you use: it types and clicks.
//!
//! `rbwl-inject --socket PATH [--size WxH]` reads commands on stdin, one per line:
//!   `move X Y`  `down [left|right|middle]`  `up [button]`  `click [button]`  `scroll V [H]` (detents, + = down)  `scrolls V N MS`
//!   `drag X0 Y0 X1 Y1 [STEPS [MS]]` (left button down at X0 Y0, STEPS interpolated moves MS apart, up at X1 Y1: a window move / resize)
//!   `rel DX DY` (relative motion, pixels, as a mouse reports it: `zwlr_virtual_pointer_v1.motion`)  `rels DX DY N MS` (N of them, MS apart)
//!   `dblclick`  `rclick` (right click)
//!   `key CODE` (evdev, press + release)  `keydown CODE`  `keyup CODE`  `type TEXT`  `sleep MS`  `quit`
//! `X Y` are pixels of the output (`--size`, default 1280x800); the tool exits at EOF / `quit`.

use std::io::BufRead;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::Duration;

use rbwayland::conn::Connection;
use rbwayland::proto;
use rbwayland::wire::Value;

const KEYMAP: &str = "xkb_keymap {\n xkb_keycodes { include \"evdev+aliases(qwerty)\" };\n xkb_types { include \"complete\" };\n xkb_compat { include \"complete\" };\n xkb_symbols { include \"pc+us+inet(evdev)\" };\n};\n\0";

fn memfd(bytes: &[u8]) -> OwnedFd {
    // SAFETY: memfd_create + write + rewind on our own fd.
    unsafe {
        let fd = libc::memfd_create(c"rbwl-keymap".as_ptr(), 0);
        assert!(fd >= 0, "memfd_create");
        let n = libc::write(fd, bytes.as_ptr().cast(), bytes.len());
        assert_eq!(n as usize, bytes.len());
        libc::lseek(fd, 0, libc::SEEK_SET);
        OwnedFd::from_raw_fd(fd)
    }
}

fn now_ms() -> u32 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime into a valid timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000) as u32
}

/// evdev code (+ shift) of an ASCII character on the US layout.
fn evdev_of(c: char) -> Option<(u32, bool)> {
    const ROWS: [(&str, u32); 3] = [("qwertyuiop", 16), ("asdfghjkl", 30), ("zxcvbnm", 44)];
    let lower = c.to_ascii_lowercase();
    for (row, base) in ROWS {
        if let Some(i) = row.find(lower) {
            return Some((base + i as u32, c.is_ascii_uppercase()));
        }
    }
    Some(match c {
        '1'..='9' => (2 + (c as u32 - '1' as u32), false),
        '0' => (11, false),
        ' ' => (57, false),
        '\n' => (28, false),
        '-' => (12, false),
        '=' => (13, false),
        '.' => (52, false),
        ',' => (51, false),
        '/' => (53, false),
        ';' => (39, false),
        ':' => (39, true),
        '@' => (3, true),
        '_' => (12, true),
        '?' => (53, true),
        _ => return None,
    })
}

fn button_code(s: &str) -> u32 {
    match s {
        "right" => 0x111,
        "middle" => 0x112,
        _ => 0x110,
    }
}

fn main() {
    let mut socket: Option<PathBuf> = None;
    let mut size = (1280u32, 800u32);
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--socket" => socket = a.next().map(PathBuf::from),
            "--size" => {
                let v = a.next().unwrap_or_default();
                let p: Vec<u32> = v.split('x').filter_map(|n| n.parse().ok()).collect();
                if p.len() == 2 {
                    size = (p[0], p[1]);
                }
            }
            _ => {
                eprintln!("usage: rbwl-inject --socket PATH [--size WxH]   (commands on stdin)");
                std::process::exit(2);
            }
        }
    }
    let mut c = match &socket {
        Some(p) => Connection::connect_path(p),
        None => Connection::connect_env(),
    }
    .expect("connect");
    c.init_registry().expect("registry");
    c.roundtrip(Duration::from_secs(5)).expect("roundtrip");
    let seat = c.find_global("wl_seat").cloned().expect("wl_seat");
    let pm = c.find_global("zwlr_virtual_pointer_manager_v1").cloned().expect("zwlr_virtual_pointer_manager_v1");
    let km = c.find_global("zwp_virtual_keyboard_manager_v1").cloned().expect("zwp_virtual_keyboard_manager_v1");
    let seat_id = c.bind(&seat, &proto::wl_seat::INTERFACE, 1).unwrap();
    let pm_id = c.bind(&pm, &proto::zwlr_virtual_pointer_manager_v1::INTERFACE, 1).unwrap();
    let km_id = c.bind(&km, &proto::zwp_virtual_keyboard_manager_v1::INTERFACE, 1).unwrap();
    let ptr = c.create(pm_id, proto::zwlr_virtual_pointer_manager_v1::req::CREATE_VIRTUAL_POINTER, &proto::zwlr_virtual_pointer_v1::INTERFACE, |id| vec![Value::Object(seat_id), Value::NewId(id)]).unwrap();
    let kbd = c.create(km_id, proto::zwp_virtual_keyboard_manager_v1::req::CREATE_VIRTUAL_KEYBOARD, &proto::zwp_virtual_keyboard_v1::INTERFACE, |id| vec![Value::Object(seat_id), Value::NewId(id)]).unwrap();
    let km_fd = memfd(KEYMAP.as_bytes());
    c.request(kbd, proto::zwp_virtual_keyboard_v1::req::KEYMAP, vec![Value::Uint(1), Value::Fd(km_fd), Value::Uint(KEYMAP.len() as u32)]).unwrap();
    c.roundtrip(Duration::from_secs(5)).expect("roundtrip");
    eprintln!("rbwl-inject: virtual pointer + keyboard up");

    let key = |c: &mut Connection, code: u32, down: bool| {
        c.request(kbd, proto::zwp_virtual_keyboard_v1::req::KEY, vec![Value::Uint(now_ms()), Value::Uint(code), Value::Uint(down as u32)]).unwrap();
        c.flush().unwrap();
    };
    let mods = |c: &mut Connection, depressed: u32| {
        c.request(kbd, proto::zwp_virtual_keyboard_v1::req::MODIFIERS, vec![Value::Uint(depressed), Value::Uint(0), Value::Uint(0), Value::Uint(0)]).unwrap();
        c.flush().unwrap();
    };
    let button = |c: &mut Connection, code: u32, down: bool| {
        c.request(ptr, proto::zwlr_virtual_pointer_v1::req::BUTTON, vec![Value::Uint(now_ms()), Value::Uint(code), Value::Uint(down as u32)]).unwrap();
        c.request(ptr, proto::zwlr_virtual_pointer_v1::req::FRAME, vec![]).unwrap();
        c.flush().unwrap();
    };
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim_end();
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        let nums: Vec<f64> = rest.split_whitespace().filter_map(|n| n.parse().ok()).collect();
        match verb {
            "move" if nums.len() >= 2 => {
                c.request(ptr, proto::zwlr_virtual_pointer_v1::req::MOTION_ABSOLUTE, vec![Value::Uint(now_ms()), Value::Uint(nums[0] as u32), Value::Uint(nums[1] as u32), Value::Uint(size.0), Value::Uint(size.1)]).unwrap();
                c.request(ptr, proto::zwlr_virtual_pointer_v1::req::FRAME, vec![]).unwrap();
                c.flush().unwrap();
            }
            "rel" if nums.len() >= 2 => {
                c.request(ptr, proto::zwlr_virtual_pointer_v1::req::MOTION, vec![Value::Uint(now_ms()), Value::fixed(nums[0]), Value::fixed(nums[1])]).unwrap();
                c.request(ptr, proto::zwlr_virtual_pointer_v1::req::FRAME, vec![]).unwrap();
                c.flush().unwrap();
            }
            "rels" if nums.len() >= 4 => {
                for _ in 0..nums[2] as u32 {
                    c.request(ptr, proto::zwlr_virtual_pointer_v1::req::MOTION, vec![Value::Uint(now_ms()), Value::fixed(nums[0]), Value::fixed(nums[1])]).unwrap();
                    c.request(ptr, proto::zwlr_virtual_pointer_v1::req::FRAME, vec![]).unwrap();
                    c.flush().unwrap();
                    std::thread::sleep(Duration::from_micros((nums[3] * 1000.0) as u64));
                }
            }
            "down" => button(&mut c, button_code(rest.trim()), true),
            "up" => button(&mut c, button_code(rest.trim()), false),
            "click" => {
                button(&mut c, button_code(rest.trim()), true);
                std::thread::sleep(Duration::from_millis(60));
                button(&mut c, button_code(rest.trim()), false);
            }
            "drag" if nums.len() >= 4 => {
                let (steps, ms) = (nums.get(4).copied().unwrap_or(20.0).max(1.0) as u32, nums.get(5).copied().unwrap_or(16.0));
                let mv = |c: &mut Connection, x: f64, y: f64| {
                    c.request(ptr, proto::zwlr_virtual_pointer_v1::req::MOTION_ABSOLUTE, vec![Value::Uint(now_ms()), Value::Uint(x.round() as u32), Value::Uint(y.round() as u32), Value::Uint(size.0), Value::Uint(size.1)]).unwrap();
                    c.request(ptr, proto::zwlr_virtual_pointer_v1::req::FRAME, vec![]).unwrap();
                    c.flush().unwrap();
                };
                mv(&mut c, nums[0], nums[1]);
                std::thread::sleep(Duration::from_millis(120));
                button(&mut c, 0x110, true);
                std::thread::sleep(Duration::from_millis(120));
                for i in 1..=steps {
                    let t = i as f64 / steps as f64;
                    mv(&mut c, nums[0] + (nums[2] - nums[0]) * t, nums[1] + (nums[3] - nums[1]) * t);
                    std::thread::sleep(Duration::from_micros((ms * 1000.0) as u64));
                    // keep the connection serviced during the drag
                    let _ = c.roundtrip(Duration::from_secs(2));
                }
                std::thread::sleep(Duration::from_millis(150));
                button(&mut c, 0x110, false);
            }
            "dblclick" => {
                for _ in 0..2 {
                    button(&mut c, 0x110, true);
                    std::thread::sleep(Duration::from_millis(40));
                    button(&mut c, 0x110, false);
                    std::thread::sleep(Duration::from_millis(80));
                }
            }
            "rclick" => {
                button(&mut c, 0x111, true);
                std::thread::sleep(Duration::from_millis(60));
                button(&mut c, 0x111, false);
            }
            "scroll" if !nums.is_empty() => {
                let t = now_ms();
                for (axis, v) in [(0u32, nums[0]), (1u32, nums.get(1).copied().unwrap_or(0.0))] {
                    if v != 0.0 {
                        c.request(ptr, proto::zwlr_virtual_pointer_v1::req::AXIS_SOURCE, vec![Value::Uint(0)]).unwrap();
                        c.request(ptr, proto::zwlr_virtual_pointer_v1::req::AXIS_DISCRETE, vec![Value::Uint(t), Value::Uint(axis), Value::fixed(v * 15.0), Value::Int(v as i32)]).unwrap();
                    }
                }
                c.request(ptr, proto::zwlr_virtual_pointer_v1::req::FRAME, vec![]).unwrap();
                c.flush().unwrap();
            }
            // `scrolls V N MS`: N wheel detents of V, one every MS milliseconds (a steady scroll for frame-time measurements)
            "scrolls" if nums.len() >= 3 => {
                for _ in 0..nums[1] as u32 {
                    let t = now_ms();
                    c.request(ptr, proto::zwlr_virtual_pointer_v1::req::AXIS_SOURCE, vec![Value::Uint(0)]).unwrap();
                    c.request(ptr, proto::zwlr_virtual_pointer_v1::req::AXIS_DISCRETE, vec![Value::Uint(t), Value::Uint(0), Value::fixed(nums[0] * 15.0), Value::Int(nums[0] as i32)]).unwrap();
                    c.request(ptr, proto::zwlr_virtual_pointer_v1::req::FRAME, vec![]).unwrap();
                    c.flush().unwrap();
                    std::thread::sleep(Duration::from_micros((nums[2] * 1000.0) as u64));
                }
            }
            "key" if !nums.is_empty() => {
                key(&mut c, nums[0] as u32, true);
                std::thread::sleep(Duration::from_millis(30));
                key(&mut c, nums[0] as u32, false);
            }
            "keydown" if !nums.is_empty() => key(&mut c, nums[0] as u32, true),
            "keyup" if !nums.is_empty() => key(&mut c, nums[0] as u32, false),
            "type" => {
                for ch in rest.chars() {
                    let Some((code, shift)) = evdev_of(ch) else {
                        eprintln!("rbwl-inject: no key for {ch:?}");
                        continue;
                    };
                    if shift {
                        mods(&mut c, 1);
                    }
                    key(&mut c, code, true);
                    std::thread::sleep(Duration::from_millis(25));
                    key(&mut c, code, false);
                    if shift {
                        mods(&mut c, 0);
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
            "sleep" if !nums.is_empty() => std::thread::sleep(Duration::from_millis(nums[0] as u64)),
            "quit" => break,
            "" => {}
            _ => eprintln!("rbwl-inject: unknown command {line:?}"),
        }
        // keep the connection serviced (events are ignored)
        let _ = c.roundtrip(Duration::from_secs(2));
    }
}
