# independent re-implementation of IMapperMetadataTypes.h MetadataWriter/MetadataValue (python), for golden vectors
import struct
NAME=b"android.hardware.graphics.common.StandardMetadataType"
def i64(v): return struct.pack('<q',v)
def u64(v): return struct.pack('<Q',v)
def i32(v): return struct.pack('<i',v)
def u32(v): return struct.pack('<I',v)
def f32(v): return struct.pack('<f',v)
def s(b): return i64(len(b))+b
def hdr(t): return s(NAME)+i64(t)
def ext(name,v): return s(name)+i64(v)
def plane(comps, off, incr, stride, w, h, size, hs, vs):
    o=i64(len(comps))
    for (t,ob,sb) in comps:
        o+=ext(b"android.hardware.graphics.common.PlaneLayoutComponentType",t)+i64(ob)+i64(sb)
    o+=i64(off)+i64(incr)+i64(stride)+i64(w)+i64(h)+i64(size)+i64(hs)+i64(vs)
    return o
def show(n,b): print(n, len(b), b.hex())
show("WIDTH_1920", hdr(3)+u64(1920))
show("NAME_foo", hdr(2)+s(b"foo"))
show("FMT_RGBA", hdr(6)+i32(1))
show("FOURCC_AB24", hdr(7)+u32(0x34324241))
show("USAGE", hdr(9)+u64(0x933|(1<<32)))
show("COMPRESSION_NONE", hdr(12)+ext(b"android.hardware.graphics.common.Compression",0))
show("INTERLACED_NONE", hdr(13)+ext(b"android.hardware.graphics.common.Interlaced",0))
show("CHROMA_NONE", hdr(14)+ext(b"android.hardware.graphics.common.ChromaSiting",0))
RGBA=[(1<<10,0,8),(1<<11,8,8),(1<<12,16,8),(1<<30,24,8)]
show("PLANES_RGBA_100x10", hdr(15)+i64(1)+plane(RGBA,0,32,448,100,10,4480,1,1))
NV12=[plane([(1,0,8)],0,8,128,100,10,1280,1,1), plane([(2,0,8),(4,8,8)],1280,16,128,50,5,640,2,2)]
show("PLANES_NV12_100x10", hdr(15)+i64(2)+b"".join(NV12))
show("CROP_default_rgba", hdr(16)+i64(1)+i32(0)+i32(0)+i32(100)+i32(10))
show("DATASPACE_DISPLAY_P3", hdr(17)+i32(10<<16|2<<22|1<<27))
show("BLEND_PREMULT", hdr(18)+i32(2))
show("SMPTE2086_unset", b"")
show("SMPTE2086", hdr(19)+b"".join(f32(x) for x in [0.68,0.32,0.265,0.69,0.15,0.06,0.3127,0.329,1000.0,0.005]))
show("CTA_unset", b"")
show("CTA", hdr(20)+f32(1000.0)+f32(400.0))
show("S2094_40", hdr(21)+i64(3)+bytes([1,2,3]))
show("STRIDE_112", hdr(23)+u32(112))
show("PROTECTED_0", hdr(11)+u64(0))
print("namelen",len(NAME))
