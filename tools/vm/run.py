#!/usr/bin/env python3
"""rbvm: run a Linux x86_64 ELF as root inside a throw-away, rootless KVM microVM.

Usually started through run.sh (which builds guest-init first). See docs/VM.md.
Python stdlib only. No temp files: the initramfs lives in a memfd and every
chardev is an inherited socketpair, so nothing is left behind when we exit.
"""
import ctypes
import os
import re
import selectors
import shlex
import signal
import socket
import stat
import struct
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.realpath(__file__))
CACHE = os.path.join(HERE, ".cache")
T0 = time.monotonic()

USAGE = """\
usage: run.sh [options] <x86_64 linux ELF> [args...]
       run.sh [options] --shell [ELF [args...]]

Boots the host kernel in a rootless KVM VM, runs the program as root, streams its
stdout/stderr to ours and exits with its exit code (124 timeout, 125 VM failure).

options:
  --add PATH[:GUESTPATH]   add a file/dir (dir recursive) to the guest; ELF files
                           get their shared libraries resolved. Repeatable.
                           env: RBVM_ADD="a b:/guest/b" (whitespace separated)
  --disk IMG[,ro|rw|snapshot]
                           attach a raw image as virtio-blk (vda, vdb, ... in the
                           order given; ro = read-only, snapshot = writes thrown
                           away, default rw). A bare ext4/erofs/squashfs image is
                           mounted at /mnt/data (2nd: /mnt/data2, ...).
  --mount diskN[/P][@OFF[+SIZE]]:TARGET[:FSTYPE[:OPTS]]
                           mount a disk (N from 1), partition P of it and/or a
                           byte range (loop device) at TARGET. FSTYPE auto = sniffed
                           on the host. OPTS e.g. ro,noexec. Repeatable.
  --out-dir DIR            files the program leaves in /out appear in DIR afterwards
  --env NAME[=VALUE]       pass an extra variable (VALUE defaults to ours). Repeatable.
                           RB_*, RUST_* and CARGO_* variables are always passed.
  --module NAME            load a kernel module (e.g. erofs, loop, overlay, 9p; env RBVM_MODULES="tun,erofs");
                           dependencies are resolved. Repeatable. (fs modules for
                           --mount are added automatically)
  --net                    give the guest ONE virtio-net NIC (eth0) on qemu's user-mode ("slirp") network:
                           NAT'd by the qemu process itself, no host interface/route/iptables, no privileges.
                           Guest 10.0.2.15/24, gateway 10.0.2.2, DNS 10.0.2.3 (forwards to the host's resolver);
                           the guest configures eth0 itself (the rig loads virtio_net; env RBVM_NET=1)
  --shell                  interactive bash on the serial console (Ctrl-A X quits qemu)
  --timeout SEC            overall timeout, default 300 (env RBVM_TIMEOUT), 0 = none
  --mem MB / --smp N       guest memory / cpus (env RBVM_MEM=2048, RBVM_SMP=4)
  --debug                  kernel/console log live on stderr + timings (RBVM_DEBUG=1)
                           (RBVM_TIMING=1 prints only the timings)
  -h, --help
"""


class Interrupted(Exception):
    def __init__(self, sig):
        self.sig = sig


def die(msg, code=125):
    sys.stderr.write(f"rbvm: {msg}\n")
    sys.exit(code)


# ------------------------------------------------------------------ cpio (newc)

class Cpio:
    def __init__(self):
        self.entries = {}  # path -> (mode, kind, payload, rdev)
        self.order = []
        self.ino = 1

    def _add(self, path, mode, payload=b"", rdev=(0, 0), replace=True):
        path = os.path.normpath(path).lstrip("/")
        if not path or path == ".":
            return
        if path in self.entries and not replace:
            return
        if path not in self.entries:
            self.order.append(path)
        self.entries[path] = (mode, payload, rdev)

    def dir(self, path, mode=0o755):
        path = os.path.normpath(path).lstrip("/")
        if path in self.entries:
            return
        parent = os.path.dirname(path)
        if parent:
            self.dir("/" + parent)
        self._add(path, stat.S_IFDIR | mode)

    def parent(self, path):
        p = os.path.dirname(os.path.normpath(path))
        if p and p != "/":
            self.dir(p)

    def symlink(self, path, target):
        self.parent(path)
        self._add(path, stat.S_IFLNK | 0o777, target.encode(), replace=False)

    def node(self, path, mode, rdev):
        self.parent(path)
        self._add(path, mode, rdev=rdev)

    def data(self, path, content, mode=0o644):
        self.parent(path)
        self._add(path, stat.S_IFREG | mode, content)

    def file(self, path, src, mode):
        """Regular file whose content is read from `src` when serialising."""
        self.parent(path)
        self._add(path, stat.S_IFREG | mode, ("file", src))

    def ensure_dir(self, d):
        """Create dir `d` in the guest, reproducing any symlinked components the host has."""
        cur = "/"
        for part in [x for x in d.split("/") if x]:
            cur = os.path.join(cur, part)
            if os.path.islink(cur):
                tgt = os.readlink(cur)
                if cur.lstrip("/") not in self.entries:
                    self.parent(cur)
                    self._add(cur, stat.S_IFLNK | 0o777, tgt.encode())
                self.ensure_dir(os.path.normpath(os.path.join(os.path.dirname(cur), tgt)))
                cur = os.path.realpath(cur)
            else:
                self.dir(cur)

    def write_to(self, fd):
        out = bytearray()

        def flush():
            nonlocal out
            if out:
                os.write(fd, out)
                out = bytearray()

        def pad4(n):
            return b"\0" * ((4 - n % 4) % 4)

        for path in self.order:
            mode, payload, rdev = self.entries[path]
            if isinstance(payload, tuple):
                with open(payload[1], "rb") as f:
                    payload = f.read()
            name = path.encode() + b"\0"
            hdr = "070701" + "".join("%08X" % v for v in (
                self.ino, mode, 0, 0, 1, 0, len(payload), 0, 0, rdev[0], rdev[1], len(name), 0))
            self.ino += 1
            out += hdr.encode() + name
            out += pad4(110 + len(name))
            out += payload
            out += pad4(len(payload))
            if len(out) > (4 << 20):
                flush()
        trailer = b"TRAILER!!!\0"
        out += ("070701" + "".join("%08X" % v for v in (0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, len(trailer), 0))).encode()
        out += trailer + pad4(110 + len(trailer))
        flush()


LDSO = "/lib64/ld-linux-x86-64.so.2"


def is_elf(path):
    try:
        with open(path, "rb") as f:
            return f.read(4) == b"\x7fELF"
    except OSError:
        return False


def elf_libs(path):
    """Shared objects `path` needs (absolute host paths), via the loader's --list."""
    r = subprocess.run([LDSO, "--list", path], capture_output=True, text=True)
    libs = []
    for line in r.stdout.splitlines():
        line = line.strip()
        if "not found" in line:
            die(f"{path}: missing library: {line}")
        m = re.match(r"(?:\S+ => )?(/\S+) \(0x", line)
        if m:
            libs.append(m.group(1))
    return libs


def add_host_file(cpio, path, seen, guest=None):
    """Put a host file into the cpio at its own path (symlinks reproduced)."""
    path = os.path.abspath(path)
    gpath = guest or path
    if gpath in seen:
        return
    seen.add(gpath)
    cpio.ensure_dir(os.path.dirname(gpath))
    if os.path.islink(path):
        tgt = os.readlink(path)
        cpio.symlink(gpath, tgt)
        if guest is None:
            add_host_file(cpio, os.path.normpath(os.path.join(os.path.dirname(path), tgt)), seen)
        else:
            add_host_file(cpio, os.path.realpath(path), seen)
        return
    real = os.path.realpath(os.path.dirname(gpath)) + "/" + os.path.basename(gpath) if guest is None else gpath
    mode = stat.S_IMODE(os.stat(path).st_mode) | 0o444
    if guest is None:
        cpio.file(real, path, mode)
    else:
        cpio.file(gpath, path, mode)
    if is_elf(path):
        for lib in elf_libs(path):
            add_host_file(cpio, lib, seen)


def add_host_tree(cpio, src, guest, seen):
    src = os.path.abspath(src)
    if not os.path.isdir(src) or os.path.islink(src):
        add_host_file(cpio, src, seen, None if guest == src else guest)
        return
    cpio.ensure_dir(guest) if guest == src else cpio.dir(guest)
    for root, dirs, files in os.walk(src, followlinks=False):
        rel = os.path.relpath(root, src)
        groot = guest if rel == "." else os.path.join(guest, rel)
        cpio.dir(groot, stat.S_IMODE(os.stat(root).st_mode) | 0o700)
        for n in dirs:
            p = os.path.join(root, n)
            if os.path.islink(p):
                cpio.symlink(os.path.join(groot, n), os.readlink(p))
        for n in files:
            p = os.path.join(root, n)
            g = os.path.join(groot, n)
            if os.path.islink(p):
                cpio.symlink(g, os.readlink(p))
            elif stat.S_ISREG(os.lstat(p).st_mode):
                add_host_file(cpio, p, seen, g)


# ---------------------------------------------------------- modules and images

def load_modules_dep(release):
    base = f"/usr/lib/modules/{release}"
    dep = {}
    with open(f"{base}/modules.dep") as f:
        for line in f:
            path, _, deps = line.rstrip("\n").partition(":")
            dep[path] = deps.split()
    byname = {}
    for p in dep:
        n = os.path.basename(p).split(".ko")[0].replace("-", "_")
        byname[n] = p
    return base, dep, byname


def resolve_modules(release, names):
    """Return a list of (name, host .ko path) in load order, decompressed into the cache."""
    if not names:
        return []
    base, dep, byname = load_modules_dep(release)
    order = []

    def visit(path):
        for d in dep[path]:
            visit(d)
        if path not in order:
            order.append(path)

    for n in names:
        key = n.replace("-", "_")
        if key not in byname:
            # builtin?
            try:
                with open(f"{base}/modules.builtin") as f:
                    if any(os.path.basename(l.strip()).split(".ko")[0].replace("-", "_") == key for l in f):
                        continue
            except OSError:
                pass
            die(f"unknown kernel module {n!r}")
        visit(byname[key])
    out = []
    cdir = os.path.join(CACHE, "modules", release)
    os.makedirs(cdir, exist_ok=True)
    for p in order:
        src = f"{base}/{p}"
        name = os.path.basename(p).split(".ko")[0]
        dst = os.path.join(cdir, name + ".ko")
        if not os.path.exists(dst) or os.path.getmtime(dst) < os.path.getmtime(src):
            if src.endswith(".xz"):
                import lzma
                data = lzma.open(src).read()
            elif src.endswith(".zst"):
                data = subprocess.run(["zstd", "-dc", src], capture_output=True, check=True).stdout
            else:
                data = open(src, "rb").read()
            tmp = dst + f".{os.getpid()}"
            with open(tmp, "wb") as f:
                f.write(data)
            os.replace(tmp, dst)
        out.append((name, dst))
    return out


FS_MODULE = {"erofs": "erofs", "squashfs": "squashfs", "f2fs": "f2fs", "overlay": "overlay"}


def sniff_fs(f, off):
    def rd(o, n):
        f.seek(off + o)
        return f.read(n)
    if rd(1080, 2) == b"\x53\xef":
        return "ext4"
    if rd(1024, 4) == b"\xe2\xe1\xf5\xe0":
        return "erofs"
    if rd(0, 4) == b"hsqs":
        return "squashfs"
    if rd(1024, 4) == struct.pack("<I", 0xF2F52010):
        return "f2fs"
    return None


def gpt_partition(f, n):
    """(offset_bytes, size_bytes) of GPT partition n (1-based)."""
    f.seek(512)
    h = f.read(512)
    if h[:8] != b"EFI PART":
        die(f"image has no GPT, cannot select partition {n}")
    lba, cnt, sz = struct.unpack("<QII", h[72:88])
    f.seek(lba * 512 + (n - 1) * sz)
    e = f.read(sz)
    first, last = struct.unpack("<QQ", e[32:48])
    return first * 512, (last - first + 1) * 512


def parse_size(s):
    m = re.fullmatch(r"(0x[0-9a-fA-F]+|\d+)([KMG]?)", s)
    if not m:
        die(f"bad number {s!r}")
    return int(m.group(1), 0) * {"": 1, "K": 1 << 10, "M": 1 << 20, "G": 1 << 30}[m.group(2)]


# ------------------------------------------------------------------- main run

def parse_args(argv):
    o = dict(add=[], disks=[], mounts=[], out_dir=None, env=[], modules=[], shell=False, net=os.environ.get("RBVM_NET", "") not in ("", "0"),
             timeout=float(os.environ.get("RBVM_TIMEOUT", "300")),
             mem=os.environ.get("RBVM_MEM", "2048"), smp=os.environ.get("RBVM_SMP", "4"),
             debug=os.environ.get("RBVM_DEBUG", "") not in ("", "0"), init=None, prog=[])
    o["add"] += shlex.split(os.environ.get("RBVM_ADD", ""))
    # modules named in the environment (e.g. RBVM_MODULES="tun erofs") load like --module, so a
    # `cargo test` run through the cargo runner can ask for them
    o["modules"] += os.environ.get("RBVM_MODULES", "").replace(",", " ").split()
    i = 0
    while i < len(argv):
        a = argv[i]
        if a in ("-h", "--help"):
            sys.stdout.write(USAGE)
            sys.exit(0)
        if a == "--":
            o["prog"] = argv[i + 1:]
            break
        if not a.startswith("-") or a == "-":
            o["prog"] = argv[i:]
            break
        if a == "--shell":
            o["shell"] = True
            i += 1
            continue
        if a == "--net":
            o["net"] = True
            i += 1
            continue
        if a == "--debug":
            o["debug"] = True
            i += 1
            continue
        if "=" in a and a.startswith("--") and a.split("=", 1)[0] in (
                "--add", "--disk", "--mount", "--out-dir", "--env", "--module", "--timeout", "--mem", "--smp", "--init"):
            k, v = a.split("=", 1)
            argv = argv[:i] + [k, v] + argv[i + 1:]
            continue
        if i + 1 >= len(argv):
            die(f"option {a} needs a value", 2)
        v = argv[i + 1]
        if a == "--add":
            o["add"].append(v)
        elif a == "--disk":
            o["disks"].append(v)
        elif a == "--mount":
            o["mounts"].append(v)
        elif a == "--out-dir":
            o["out_dir"] = v
        elif a == "--env":
            o["env"].append(v)
        elif a == "--module":
            o["modules"] += v.split(",")
        elif a == "--timeout":
            o["timeout"] = float(v)
        elif a == "--mem":
            o["mem"] = v
        elif a == "--smp":
            o["smp"] = v
        elif a == "--init":
            o["init"] = v
        else:
            die(f"unknown option {a} (see --help)", 2)
        i += 2
    if not o["prog"] and not o["shell"]:
        sys.stderr.write(USAGE)
        sys.exit(2)
    return o


def build_initrd(o, release, modules):
    c = Cpio()
    seen = set()
    for d in ("/proc", "/sys", "/dev", "/tmp", "/run", "/mnt", "/out", "/root", "/etc", "/var", "/rbvm", "/usr/bin"):
        c.dir(d)
    for l in ("bin", "sbin", "lib", "lib64"):
        if os.path.islink("/" + l):
            c.symlink("/" + l, os.readlink("/" + l))
    c.dir("/tmp", 0o1777)
    c.node("/dev/console", stat.S_IFCHR | 0o600, (5, 1))
    c.node("/dev/null", stat.S_IFCHR | 0o666, (1, 3))
    c.data("/etc/passwd", b"root:x:0:0:root:/root:/bin/bash\nnobody:x:65534:65534:nobody:/:/sbin/nologin\n")
    c.data("/etc/group", b"root:x:0:\nnogroup:x:65534:\n")
    c.data("/etc/hosts", b"127.0.0.1 localhost rbvm\n::1 localhost\n")
    c.data("/etc/hostname", b"rbvm\n")
    # /init
    init = o["init"] or os.path.join(HERE, "guest-init/target/release/rbvm-init")
    c.file("/init", init, 0o755)
    for lib in elf_libs(init):
        add_host_file(c, lib, seen)

    prog = o["prog"]
    cmd = []
    if prog:
        p = prog[0]
        if "/" not in p and not os.path.exists(p):
            import shutil
            p = shutil.which(p) or p
        p = os.path.abspath(p)
        if not os.path.isfile(p):
            die(f"{prog[0]}: no such file", 127)
        if not os.access(p, os.R_OK):
            die(f"{p}: not readable", 126)
        add_host_file(c, p, seen)
        # a symlink argument runs as the symlink's own path
        cmd = [p] + prog[1:]
    if o["shell"]:
        shell_tools = ["bash", "ls", "cat", "cp", "mv", "rm", "mkdir", "rmdir", "ln", "chmod", "mount", "umount",
                       "dmesg", "ps", "grep", "sed", "find", "id", "uname", "env", "sleep", "head", "tail", "dd",
                       "losetup", "hexdump", "ip", "tar", "df", "du", "xz", "file", "stat", "touch", "sh", "echo",
                       "true", "false", "less", "vi", "ss", "lsmod", "insmod", "strace", "gdb", "xxd", "od", "wc",
                       "sort", "uniq", "tr", "cut", "diff", "basename", "dirname", "pwd", "date", "kill", "free"]
        import shutil
        for t in shell_tools:
            w = shutil.which(t)
            if w:
                add_host_file(c, w, seen)
        c.data("/root/.bashrc", b"export PS1='rbvm# '\nalias ll='ls -la'\n")
        if not cmd:
            cmd = ["/bin/bash", "-i"]
        else:
            c.data("/root/.bash_history", ("exec " + " ".join(shlex.quote(x) for x in cmd) + "\n").encode())
            cmd = ["/bin/bash", "-i"]

    for spec in o["add"]:
        src, _, g = spec.partition(":")
        if not os.path.lexists(src):
            die(f"--add {src}: no such file or directory", 2)
        src = os.path.abspath(src)
        if g:
            if not g.startswith("/"):
                die(f"--add {spec}: guest path must be absolute", 2)
            add_host_tree(c, src, g, seen)
        else:
            add_host_tree(c, src, src, seen)

    cwd = os.getcwd()
    c.dir(cwd)

    # configuration files read by guest-init
    env = []
    passthrough = [k for k in os.environ
                   if re.match(r"(RB_|RUST_|CARGO_)", k) and k not in ("RB_BINDERFS",)]
    for k in sorted(passthrough):
        env.append(f"{k}={os.environ[k]}")
    if o["shell"] and "TERM" in os.environ:
        env.append(f"TERM={os.environ['TERM']}")
    for e in o["env"]:
        if "=" in e:
            env.append(e)
        elif e in os.environ:
            env.append(f"{e}={os.environ[e]}")
    c.data("/rbvm/cmd", b"".join(x.encode() + b"\0" for x in cmd))
    c.data("/rbvm/env", b"".join(x.encode() + b"\0" for x in env))
    c.data("/rbvm/cwd", cwd.encode() + b"\n")
    flags = []
    if o["out_dir"]:
        flags.append("out")
    if o["shell"]:
        flags.append("shell")
    c.data("/rbvm/flags", ("\n".join(flags) + "\n").encode())
    mods = []
    for i, (name, path) in enumerate(modules):
        g = f"/rbvm/mod/{i:02d}-{name}.ko"
        c.file(g, path, 0o644)
        mods.append(g)
    c.data("/rbvm/modules", ("\n".join(mods) + "\n").encode())
    c.data("/rbvm/mounts", ("\n".join(o["_mountlines"]) + "\n").encode())
    return c


def plan_disks(o):
    """Validate disks, compute mount lines and the modules they need."""
    need = set(m for m in o["modules"])
    if o["net"]:
        need.add("virtio_net")
    lines = []
    disks = []
    for i, spec in enumerate(o["disks"], 1):
        path, _, mode = spec.partition(",")
        mode = mode or "rw"
        if mode not in ("ro", "rw", "snapshot"):
            die(f"--disk {spec}: mode must be ro, rw or snapshot", 2)
        path = os.path.realpath(path)
        if not os.path.isfile(path) and not stat.S_ISBLK(os.stat(path).st_mode if os.path.exists(path) else 0):
            die(f"--disk {spec}: no such image", 2)
        if mode == "rw" and not os.access(path, os.W_OK):
            die(f"--disk {path} is not writable; use ,ro or ,snapshot", 2)
        disks.append((path, mode))
        # bare filesystem image => auto mount
        with open(path, "rb") as f:
            fs = sniff_fs(f, 0)
        if fs:
            tgt = "/mnt/data" if i == 1 else f"/mnt/data{i}"
            lines.append("\t".join([f"disk{i}", tgt, fs, "ro" if mode == "ro" else "rw", "0", "0"]))
            if fs in FS_MODULE:
                need.add(FS_MODULE[fs])
    for m in o["mounts"]:
        mm = re.fullmatch(r"(disk\d+)(?:/(\d+))?(?:@([^+:]+)(?:\+([^:]+))?)?:([^:]+)(?::([^:]*))?(?::(.*))?", m)
        if not mm:
            die(f"bad --mount {m!r}", 2)
        disk, part, off, size, tgt, fst, opts = mm.groups()
        idx = int(disk[4:])
        if idx < 1 or idx > len(disks):
            die(f"--mount {m}: no such disk (have {len(disks)})", 2)
        path, dmode = disks[idx - 1]
        poff = 0
        src = disk
        with open(path, "rb") as f:
            if part:
                poff, _ = gpt_partition(f, int(part))
                src = f"{disk}/{part}"
            off_b = parse_size(off) if off else 0
            size_b = parse_size(size) if size else 0
            fst = fst or "auto"
            if fst == "auto":
                sn = sniff_fs(f, poff + off_b) if (off or not part) else sniff_fs(f, poff)
                fst = sn or "auto"
        if fst in FS_MODULE:
            need.add(FS_MODULE[fst])
        if off or size:
            need.add("loop")
        opts = opts or ("ro" if dmode == "ro" else "rw")
        lines.append("\t".join([src, tgt, fst, opts, str(off_b), str(size_b)]))
    o["_mountlines"] = lines
    return disks, sorted(need)


def main():
    o = parse_args(sys.argv[1:])
    release = os.uname().release
    kernel = os.environ.get("RBVM_KERNEL") or f"/boot/vmlinuz-{release}"
    if not os.access(kernel, os.R_OK):
        die(f"cannot read kernel {kernel} (set RBVM_KERNEL)")
    if not os.access("/dev/kvm", os.R_OK | os.W_OK):
        die("/dev/kvm is not accessible")
    qemu = os.environ.get("RBVM_QEMU", "qemu-system-x86_64")
    init = o["init"] or os.path.join(HERE, "guest-init/target/release/rbvm-init")
    if not os.path.exists(init):
        die(f"{init} missing (use run.sh)")
    out_dir = o["out_dir"]
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)

    disks, need_mods = plan_disks(o)
    modules = resolve_modules(release, need_mods)
    cpio = build_initrd(o, release, modules)
    initfd = os.memfd_create("rbvm-initrd")
    cpio.write_to(initfd)
    t_built = time.monotonic()

    debug = o["debug"]
    shell = o["shell"]
    names = ["con", "stdout", "stderr", "ctl"] + (["out"] if out_dir else [])
    pairs = {}
    for n in names:
        pairs[n] = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)

    cmdline = "console=ttyS0 panic=-1 rdinit=/init 8250.nr_uarts=1 random.trust_cpu=on"
    cmdline += " loglevel=7" if debug else " quiet loglevel=3"
    args = [qemu, "-enable-kvm", "-machine", os.environ.get("RBVM_MACHINE", "pc,accel=kvm"), "-cpu", "host", "-smp", str(o["smp"]), "-m", str(o["mem"]),
            "-nodefaults", "-no-user-config", "-display", "none", "-monitor", "none", "-no-reboot",
            "-kernel", kernel, "-initrd", f"/dev/fd/{initfd}", "-append", cmdline]
    pass_fds = [initfd]
    if shell:
        args += ["-serial", "mon:stdio"]
    else:
        args += ["-chardev", f"socket,id=con,fd={pairs['con'][1].fileno()}", "-serial", "chardev:con"]
        pass_fds.append(pairs["con"][1].fileno())
    args += ["-device", "virtio-serial-pci,id=vs,max_ports=8"]
    for n in names[1:]:
        fd = pairs[n][1].fileno()
        pass_fds.append(fd)
        args += ["-chardev", f"socket,id=c_{n},fd={fd}", "-device", f"virtserialport,chardev=c_{n},name=rb.{n},bus=vs.0"]
    if o["net"]:
        # qemu's own user-mode stack (libslirp, inside this qemu process): rootless, nothing on the host changes
        args += ["-netdev", "user,id=rbnet0,net=10.0.2.0/24,host=10.0.2.2,dns=10.0.2.3",
                 "-device", "virtio-net-pci,netdev=rbnet0,mac=52:54:00:12:34:56"]
    for i, (path, mode) in enumerate(disks, 1):
        extra = {"ro": ",readonly=on", "snapshot": ",snapshot=on", "rw": ""}[mode]
        args += ["-drive", f"if=none,id=d{i},file={path},format=raw,cache=writeback,aio=threads{extra}",
                 "-device", f"virtio-blk-pci,drive=d{i},serial=rbd{i}"]

    def preexec():
        ctypes.CDLL(None, use_errno=True).prctl(1, signal.SIGKILL)  # PR_SET_PDEATHSIG
        if not shell:
            signal.signal(signal.SIGINT, signal.SIG_IGN)

    state = {"sig": None}

    def on_sig(s, _f):
        raise Interrupted(s)

    for s in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT):
        signal.signal(s, on_sig)

    env = dict(os.environ)
    env["TMPDIR"] = os.environ.get("TMPDIR") or os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".work", "tmp")  # for -snapshot (never /tmp or XDG_RUNTIME_DIR: RAM)
    os.makedirs(env["TMPDIR"], exist_ok=True)
    proc = subprocess.Popen(args, pass_fds=pass_fds, preexec_fn=preexec, env=env,
                            stdin=None if shell else subprocess.DEVNULL,
                            stdout=None if shell else subprocess.PIPE,
                            stderr=None if shell else subprocess.STDOUT)
    for n in names:
        pairs[n][1].close()
    os.close(initfd)
    t_started = time.monotonic()

    sel = selectors.DefaultSelector()
    socks = {n: pairs[n][0] for n in names}
    for n, s in socks.items():
        s.setblocking(False)
        sel.register(s, selectors.EVENT_READ, n)
    if proc.stdout:
        os.set_blocking(proc.stdout.fileno(), False)
        sel.register(proc.stdout, selectors.EVENT_READ, "qemu")
    console = bytearray()
    qemu_out = bytearray()
    outbuf = bytearray()
    ctlbuf = bytearray()
    warnings = []
    exit_code = None
    expect = None  # (stdout, stderr, out) byte counts announced by the guest
    got = {"stdout": 0, "stderr": 0, "out": 0}
    acked = False
    first_out = None
    deadline = None if not o["timeout"] else time.monotonic() + o["timeout"]
    timed_out = False
    status = None

    def emit(fd, data):
        try:
            while data:
                n = os.write(fd, data)
                data = data[n:]
        except OSError:
            pass

    def maybe_ack():
        nonlocal acked
        if expect and not acked and all(got[k] >= v for k, v in zip(("stdout", "stderr", "out"), expect)):
            acked = True
            try:
                socks["ctl"].send(b"ACK\n")
            except OSError:
                pass

    def handle(name, data):
        nonlocal first_out, exit_code, expect
        if name in got:
            got[name] += len(data)
        if name == "stdout":
            first_out = first_out or time.monotonic()
            emit(1, data)
        elif name == "stderr":
            first_out = first_out or time.monotonic()
            emit(2, data)
        elif name == "con":
            console.extend(data)
            if len(console) > (1 << 20):
                del console[:len(console) - (1 << 20)]
            if debug:
                emit(2, data)
        elif name == "qemu":
            qemu_out.extend(data)
        elif name == "out":
            outbuf.extend(data)
        elif name == "ctl":
            ctlbuf.extend(data)
            while b"\n" in ctlbuf:
                line, _, rest = bytes(ctlbuf).partition(b"\n")
                ctlbuf[:] = rest
                line = line.decode(errors="replace")
                if line.startswith("EXIT "):
                    f = line.split()
                    exit_code = int(f[1]) & 0xFF
                    expect = tuple(int(x) for x in f[2:5]) if len(f) >= 5 else (0, 0, 0)
                elif line.startswith("WARN "):
                    warnings.append(line[5:])

    try:
        while sel.get_map():
            if deadline is not None and time.monotonic() > deadline:
                timed_out = True
                break
            if exit_code is not None and proc.poll() is None and time.monotonic() > (state.get("exit_seen") or 1e18) + 10:
                break  # VM refuses to power off after the program finished
            if exit_code is not None and "exit_seen" not in state:
                state["exit_seen"] = time.monotonic()
            for key, _ in sel.select(0.2):
                try:
                    data = os.read(key.fileobj.fileno(), 1 << 20)
                except (BlockingIOError, InterruptedError):
                    continue
                except OSError:
                    data = b""
                if not data:
                    sel.unregister(key.fileobj)
                    continue
                handle(key.data, data)
                maybe_ack()
            if exit_code is not None and "exit_seen" not in state:
                state["exit_seen"] = time.monotonic()
        if not timed_out:
            status = proc.wait(timeout=15)
    except subprocess.TimeoutExpired:
        pass
    except Interrupted as e:
        state["sig"] = e.sig
    finally:
        if proc.poll() is None:
            proc.kill()
        try:
            proc.wait(timeout=5)
        except Exception:
            pass
        for s in socks.values():
            s.close()

    t_end = time.monotonic()
    if state["sig"] is not None:
        sys.exit(128 + state["sig"])
    for w in warnings:
        sys.stderr.write(f"rbvm: guest warning: {w}\n")
    if timed_out:
        sys.stderr.write(f"rbvm: timeout after {o['timeout']:g}s, VM killed\n")
        if debug or exit_code is None:
            pass
        sys.exit(124)
    if exit_code is None:
        sys.stderr.write("rbvm: the VM ended without reporting an exit code (kernel panic or init failure)\n")
        if qemu_out:
            sys.stderr.write("--- qemu output ---\n" + qemu_out.decode(errors="replace"))
        if console and not debug:
            sys.stderr.write("--- guest console ---\n" + console.decode(errors="replace"))
            if not console.endswith(b"\n"):
                sys.stderr.write("\n")
        sys.exit(125)
    if out_dir and outbuf:
        import tarfile
        import io
        try:
            with tarfile.open(fileobj=io.BytesIO(bytes(outbuf)), mode="r:") as t:
                t.extractall(out_dir, filter="tar")
        except Exception as e:
            sys.stderr.write(f"rbvm: extracting /out into {out_dir}: {e}\n")
            exit_code = exit_code or 125
    if debug or os.environ.get("RBVM_TIMING"):
        sys.stderr.write(
            f"rbvm: timings: initrd {1000*(t_built-T0):.0f} ms, qemu spawned {1000*(t_started-T0):.0f} ms, "
            f"first output {1000*((first_out or t_end)-T0):.0f} ms, done {1000*(t_end-T0):.0f} ms\n")
    sys.exit(exit_code)


if __name__ == "__main__":
    main()
