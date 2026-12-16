import os, fcntl, struct, sys
print("uid", os.getuid(), "groups", os.getgroups())
for p in ["/dev/dri/renderD128", "/dev/dma_heap/system"]:
    try:
        fd = os.open(p, os.O_RDWR | os.O_CLOEXEC); print("open", p, "ok", os.fstat(fd).st_rdev and (os.major(os.fstat(fd).st_rdev), os.minor(os.fstat(fd).st_rdev)))
        if "dri" in p:
            # DRM_IOCTL_VERSION
            buf = bytearray(64); b = fcntl.ioctl(fd, 0xC0406400, buf, True)
            name_len = struct.unpack_from("@iiiiQ", buf, 0)[4] if False else None
        else:
            # DMA_HEAP_IOCTL_ALLOC 1 MiB
            d = bytearray(struct.pack("QIIQ", 1 << 20, 0, os.O_RDWR | os.O_CLOEXEC, 0))
            fcntl.ioctl(fd, 0xC0184800, d, True); l, f, _, _ = struct.unpack("QIIQ", d); print("dma-buf alloc ok fd", f)
    except Exception as e:
        print("open/ioctl", p, "FAILED", e)
print("sys/dev/char:", sorted(os.listdir("/sys/dev/char"))[:3] if os.path.isdir("/sys/dev/char") else None)
try:
    print("render sysfs:", os.listdir("/sys/dev/char/226:128/device")[:6]); print("vendor", open("/sys/dev/char/226:128/device/vendor").read().strip())
except Exception as e: print("sysfs render", e)
# after dropping to uid 1000 with setgroups([]) (what Command::uid does) and with setgid only (supplementary kept)
pid = os.fork()
if pid == 0:
    os.setgid(1000); os.setuid(1000)  # supplementary groups kept
    for p in ["/dev/dri/renderD128", "/dev/dma_heap/system"]:
        try: os.close(os.open(p, os.O_RDWR)); print("uid1000(keep groups) open", p, "ok")
        except Exception as e: print("uid1000(keep groups) open", p, e)
    os._exit(0)
os.waitpid(pid, 0)
pid = os.fork()
if pid == 0:
    os.setgroups([]); os.setgid(1000); os.setuid(1000)
    for p in ["/dev/dri/renderD128", "/dev/dma_heap/system"]:
        try: os.close(os.open(p, os.O_RDWR)); print("uid1000(setgroups[]) open", p, "ok")
        except Exception as e: print("uid1000(setgroups[]) open", p, e)
    os._exit(0)
os.waitpid(pid, 0)
