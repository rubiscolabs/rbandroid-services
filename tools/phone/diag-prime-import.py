import fcntl, os, struct, ctypes, errno
def ioctl(fd, req, buf):
    b = bytearray(buf)
    r = fcntl.ioctl(fd, req, b, True)
    return bytes(b)
heap = os.open('/dev/dma_heap/system', os.O_RDWR)
drm = os.open('/dev/dri/renderD128', os.O_RDWR)
for size in (4096*1216*... if False else 1186*950*4, 4864*950, 1216*4*1024, 4<<20):
    try:
        out = ioctl(heap, 0xc0184800, struct.pack('QIIQ', size, 0, os.O_RDWR|os.O_CLOEXEC, 0))
        ln, fd, ff, hf = struct.unpack('QIIQ', out)
        try:
            o2 = ioctl(drm, 0xc00c642e, struct.pack('IIi', 0, 2, fd))
            print(size, 'heap fd', fd, 'PRIME import OK handle', struct.unpack('IIi', o2)[0])
        except OSError as e:
            print(size, 'heap fd', fd, 'PRIME import FAILED', errno.errorcode[e.errno], e)
        os.close(fd)
    except OSError as e:
        print(size, 'heap alloc failed', e)
