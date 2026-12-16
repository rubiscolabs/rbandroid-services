//! Allocate a buffer with rbgralloc on the host's dma-heap and hand it to a bionic process that imports it into Mesa's radv.
//!
//! `gralloc_vk [--size WxH] -- CMD ARGS...`
//!
//! Allocates a W x H RGBA_8888 buffer (default 256x128; usage GPU_TEXTURE | GPU_RENDER_TARGET | CPU_READ_OFTEN | CPU_WRITE_OFTEN, what a
//! swapchain buffer asks for plus CPU access) through `rbgralloc::Allocator` on `/dev/dma_heap/system` (no fallback: radv cannot import a
//! memfd), puts the plane fds at 100.. in the child, and runs `CMD ARGS... --fds 100[,101..] --ints <the 24 handle ints>`. Normally CMD is
//! `tools/android/gl/hostns.sh ... -- /tmp/probe/vkgralloc --mapper ...` (tools/android/gl/gralloc-vk-test.sh builds and runs all of it).
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::Command;

use rbgralloc::{Allocator, Descriptor, DmaHeapBacking};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let (mut w, mut h) = (256, 128);
    while !args.is_empty() && args[0] != "--" {
        match args[0].as_str() {
            "--size" => {
                let (a, b) = args[1].split_once('x').expect("--size WxH");
                (w, h) = (a.parse().unwrap(), b.parse().unwrap());
                args.drain(..2);
            }
            o => panic!("unknown option {o}"),
        }
    }
    args.remove(0);
    let backing = DmaHeapBacking::system().expect("/dev/dma_heap/system must open (group video)");
    let alloc = Allocator::new(backing);
    let usage: u64 = (1 << 8) | (1 << 9) | 3 | (3 << 4); // GPU_TEXTURE | GPU_RENDER_TARGET | CPU_READ_OFTEN | CPU_WRITE_OFTEN
    let d = Descriptor { name: b"gralloc_vk".to_vec(), width: w, height: h, layer_count: 1, format: 1 /*RGBA_8888*/, usage, ..Default::default() };
    let buf = alloc.allocate(&d).expect("allocate");
    eprintln!("gralloc_vk: {} {}x{} stride {} px, {} plane fd(s), ints {:08x?}", alloc.backing_kind(), w, h, buf.stride, buf.fds.len(), &buf.ints[..4]);
    let raw: Vec<i32> = buf.fds.iter().map(|f| f.as_raw_fd()).collect();
    let fds: Vec<String> = (0..raw.len()).map(|i| (100 + i).to_string()).collect();
    let ints: Vec<String> = buf.ints.iter().map(|i| format!("{:#x}", *i as u32)).collect();
    let mut c = Command::new(&args[0]);
    c.args(&args[1..]).arg("--fds").arg(fds.join(",")).arg("--ints").arg(ints.join(","));
    let targets: Vec<i32> = (0..raw.len() as i32).map(|i| 100 + i).collect();
    // SAFETY: only dup2 (async-signal-safe) between fork and exec; dup2 clears O_CLOEXEC on the new descriptor.
    unsafe {
        c.pre_exec(move || {
            for (s, t) in raw.iter().zip(&targets) {
                if libc::dup2(*s, *t) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let st = c.status().expect("spawn");
    drop(buf);
    std::process::exit(st.code().unwrap_or(1));
}
