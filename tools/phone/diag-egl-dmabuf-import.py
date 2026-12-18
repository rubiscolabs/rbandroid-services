import ctypes, fcntl, os, struct, sys
egl = ctypes.CDLL('libEGL.so.1')
egl.eglGetProcAddress.restype = ctypes.c_void_p
egl.eglGetProcAddress.argtypes = [ctypes.c_char_p]
egl.eglGetError.restype = ctypes.c_int
gpd = ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_uint, ctypes.c_void_p, ctypes.c_void_p)(egl.eglGetProcAddress(b'eglGetPlatformDisplayEXT'))
dpy = gpd(0x31DD, None, None)   # EGL_PLATFORM_SURFACELESS_MESA
maj, mi = ctypes.c_int(), ctypes.c_int()
egl.eglInitialize.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p]
assert egl.eglInitialize(ctypes.c_void_p(dpy), ctypes.byref(maj), ctypes.byref(mi)), hex(egl.eglGetError())
egl.eglQueryString.restype = ctypes.c_char_p
egl.eglQueryString.argtypes = [ctypes.c_void_p, ctypes.c_int]
print('EGL', maj.value, mi.value, egl.eglQueryString(ctypes.c_void_p(dpy), 0x3053), egl.eglQueryString(ctypes.c_void_p(dpy), 0x3055)[:0])
create = ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint, ctypes.c_void_p, ctypes.POINTER(ctypes.c_int32))(egl.eglGetProcAddress(b'eglCreateImageKHR'))
heap = os.open('/dev/dma_heap/system', os.O_RDWR)
def alloc(size):
    b = bytearray(struct.pack('QIIQ', size, 0, os.O_RDWR | os.O_CLOEXEC, 0))
    fcntl.ioctl(heap, 0xc0184800, b, True)
    return struct.unpack('QIIQ', bytes(b))[1]
def tryimp(w, h, stride, fourcc, mod, size=None):
    fd = alloc(size or ((stride * h + 4095) // 4096 * 4096))
    a = [0x3057, w, 0x3056, h, 0x3271, fourcc, 0x3272, fd, 0x3273, 0, 0x3274, stride]
    if mod is not None:
        a += [0x3443, mod & 0xffffffff, 0x3444, mod >> 32]
    a += [0x3038]
    arr = (ctypes.c_int32 * len(a))(*a)
    egl.eglGetError()
    img = create(ctypes.c_void_p(dpy), None, 0x3270, None, arr)
    err = egl.eglGetError()
    print('%4dx%-4d stride %5d fourcc %08x mod %s size %d -> %s' % (w, h, stride, fourcc, 'none' if mod is None else hex(mod), size or stride*h, 'OK' if img else 'FAIL err %#x' % err))
    os.close(fd)
ABGR, ARGB, XBGR = 0x34324241, 0x34325241, 0x34324258
for fcc in (ABGR, ARGB):
    for mod in (None, 0, 0x00ffffffffffffff):
        tryimp(1186, 950, 4864, fcc, mod)
tryimp(1186, 950, 4864, ABGR, 0, size=4864*1024)
tryimp(1080, 2340, 4352, ABGR, 0)
tryimp(1080, 2340, 4352, ABGR, None, size=4352*2368)
tryimp(1024, 1024, 4096, ABGR, 0)
tryimp(256, 256, 1024, ABGR, 0)
tryimp(1080, 2340, 4352, ABGR, 0, size=(4352*2340+ 65535)//65536*65536)
print('--- size sweep, 1186x950 stride 4864 (page-rounded sizes)')
for rows in (950, 951, 952, 953, 956, 960, 976, 992):
    tryimp(1186, 950, 4864, ABGR, 0, size=((4864*rows + 4095)//4096)*4096)
print('--- heights vs size = stride*h page-rounded')
for h in (1, 2, 3, 5, 7, 9, 17, 33, 61, 100, 193, 161, 950, 951, 952, 1023, 2339, 2340):
    tryimp(1186, h, 4864, ABGR, 0)
