import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.graphics.PixelFormat;
import android.hardware.HardwareBuffer;
import android.media.Image;
import android.media.ImageReader;
import android.media.ImageWriter;
import android.os.Parcel;
import android.view.Surface;

import java.io.FileWriter;
import java.nio.ByteBuffer;

/**
 * Drives the REAL libui/libgui/libandroid_runtime (app_process64) against the Rubisco gralloc: every step allocates a
 * graphic buffer through GraphicBufferAllocator -> Gralloc5 -> IAllocator (our service) and maps/locks it through the
 * AIMapper library (mapper.rubisco.so): HardwareBuffer.create, a Parcel round trip (GraphicBuffer flatten / unflatten +
 * importBuffer + validateBufferSize), Surface.lockCanvas -> ImageReader (the app's first-draw path: dequeueBuffer, CPU lock,
 * write, unlock, queueBuffer, acquire, CPU lock for reading), and a YUV_420_888 round trip through ImageWriter (lockYCbCr).
 * Output: /data/out/grallocprobe.txt and the log (tag System.out), one "PASS|FAIL name" line per step, "DONE fails=N" at the end.
 */
public class GrallocProbe {
    static final StringBuilder OUT = new StringBuilder();
    static int fails = 0;

    interface Step {
        String run() throws Exception;
    }

    static void step(String name, Step s) {
        String line;
        try {
            String detail = s.run();
            line = "PASS " + name + (detail == null || detail.isEmpty() ? "" : "  [" + detail + "]");
        } catch (Throwable t) {
            fails++;
            java.io.StringWriter sw = new java.io.StringWriter();
            t.printStackTrace(new java.io.PrintWriter(sw));
            String st = sw.toString();
            line = "FAIL " + name + ": " + t + "\n" + st.substring(0, Math.min(st.length(), 700));
        }
        System.out.println(line);
        OUT.append(line).append('\n');
        flush();
    }

    static void flush() {
        try (FileWriter w = new FileWriter("/data/out/grallocprobe.txt")) {
            w.write(OUT.toString());
        } catch (Exception e) {
            // the output directory is optional
        }
    }

    static void eq(String what, long got, long want) {
        if (got != want) throw new AssertionError(what + ": got " + got + ", wanted " + want);
    }

    static Image waitImage(ImageReader r) throws Exception {
        for (int i = 0; i < 100; i++) {
            Image img = r.acquireNextImage();
            if (img != null) return img;
            Thread.sleep(50);
        }
        throw new AssertionError("no image arrived in the ImageReader within 5 s");
    }

    public static void main(String[] args) throws Exception {
        final long CPU = HardwareBuffer.USAGE_CPU_READ_OFTEN | HardwareBuffer.USAGE_CPU_WRITE_OFTEN;

        step("HardwareBuffer.create RGBA_8888 64x48 (allocate2 + importBuffer + validate)", () -> {
            HardwareBuffer hb = HardwareBuffer.create(64, 48, HardwareBuffer.RGBA_8888, 1, CPU | HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE);
            eq("width", hb.getWidth(), 64);
            eq("height", hb.getHeight(), 48);
            eq("format", hb.getFormat(), HardwareBuffer.RGBA_8888);
            eq("layers", hb.getLayers(), 1);
            long id = hb.getId();
            long u = hb.getUsage();
            if ((u & CPU) != CPU) throw new AssertionError("usage " + u);
            hb.close();
            return "id=0x" + Long.toHexString(id) + " usage=0x" + Long.toHexString(u);
        });

        step("HardwareBuffer Parcel round trip (flatten/unflatten, getTransportSize, importBuffer in the receiver)", () -> {
            HardwareBuffer hb = HardwareBuffer.create(100, 10, HardwareBuffer.RGBA_8888, 1, CPU);
            Parcel p = Parcel.obtain();
            hb.writeToParcel(p, 0);
            int size = p.dataSize();
            p.setDataPosition(0);
            HardwareBuffer hb2 = HardwareBuffer.CREATOR.createFromParcel(p);
            p.recycle();
            eq("width", hb2.getWidth(), 100);
            eq("height", hb2.getHeight(), 10);
            eq("format", hb2.getFormat(), HardwareBuffer.RGBA_8888);
            eq("id", hb2.getId(), hb.getId());
            return "parcel " + size + " bytes, id=0x" + Long.toHexString(hb2.getId());
        });

        step("HardwareBuffer BLOB 4096x1", () -> {
            HardwareBuffer hb = HardwareBuffer.create(4096, 1, HardwareBuffer.BLOB, 1, CPU | HardwareBuffer.USAGE_GPU_DATA_BUFFER);
            eq("width", hb.getWidth(), 4096);
            eq("format", hb.getFormat(), HardwareBuffer.BLOB);
            return "";
        });

        step("HardwareBuffer.create refuses what the allocator refuses (protected content)", () -> {
            try {
                HardwareBuffer.create(64, 48, HardwareBuffer.RGBA_8888, 1, HardwareBuffer.USAGE_PROTECTED_CONTENT);
            } catch (IllegalArgumentException | IllegalStateException e) {
                return "refused: " + e.getMessage();
            }
            throw new AssertionError("a protected buffer was allocated");
        });

        step("Surface.lockCanvas -> unlockCanvasAndPost -> ImageReader.acquireNextImage (RGBA_8888: THE FIRST DRAW PATH)", () -> {
            ImageReader reader = ImageReader.newInstance(64, 48, PixelFormat.RGBA_8888, 3);
            Surface s = reader.getSurface();
            Canvas c = s.lockCanvas(null);
            c.drawColor(Color.argb(255, 0x33, 0x66, 0x99));
            s.unlockCanvasAndPost(c);
            Image img = waitImage(reader);
            Image.Plane pl = img.getPlanes()[0];
            ByteBuffer b = pl.getBuffer();
            int rs = pl.getRowStride(), ps = pl.getPixelStride();
            eq("pixelStride", ps, 4);
            if (rs < 64 * 4) throw new AssertionError("rowStride " + rs);
            int o = 20 * rs + 30 * ps;
            int r = b.get(o) & 0xff, g = b.get(o + 1) & 0xff, bl = b.get(o + 2) & 0xff, al = b.get(o + 3) & 0xff;
            if (r != 0x33 || g != 0x66 || bl != 0x99 || al != 0xff) {
                throw new AssertionError(String.format("pixel (30,20) = %02x %02x %02x %02x, wanted 33 66 99 ff", r, g, bl, al));
            }
            HardwareBuffer hb = img.getHardwareBuffer();
            String d = "rowStride=" + rs + " hb=" + hb.getWidth() + "x" + hb.getHeight() + " id=0x" + Long.toHexString(hb.getId());
            hb.close();
            img.close();
            reader.close();
            return d;
        });

        step("Surface.lockCanvas twice (buffer cycling: dequeue, lock, unlock, queue, release)", () -> {
            ImageReader reader = ImageReader.newInstance(32, 32, PixelFormat.RGBA_8888, 2);
            Surface s = reader.getSurface();
            for (int i = 0; i < 6; i++) {
                Canvas c = s.lockCanvas(null);
                c.drawColor(Color.argb(255, i * 30, 0, 255 - i * 30));
                s.unlockCanvasAndPost(c);
                Image img = waitImage(reader);
                ByteBuffer b = img.getPlanes()[0].getBuffer();
                if ((b.get(0) & 0xff) != i * 30) throw new AssertionError("frame " + i + " red=" + (b.get(0) & 0xff));
                img.close();
            }
            reader.close();
            return "6 frames";
        });

        step("RGB_565 through the same path", () -> {
            ImageReader reader = ImageReader.newInstance(48, 16, PixelFormat.RGB_565, 2);
            Surface s = reader.getSurface();
            Canvas c = s.lockCanvas(null);
            c.drawColor(Color.rgb(255, 0, 0));
            s.unlockCanvasAndPost(c);
            Image img = waitImage(reader);
            Image.Plane pl = img.getPlanes()[0];
            ByteBuffer b = pl.getBuffer();
            int v = (b.get(0) & 0xff) | ((b.get(1) & 0xff) << 8);
            eq("565 red", v, 0xF800);
            eq("pixelStride", pl.getPixelStride(), 2);
            String d = "rowStride=" + pl.getRowStride();
            img.close();
            reader.close();
            return d;
        });

        step("YUV_420_888 through ImageWriter -> ImageReader (lockYCbCr from PLANE_LAYOUTS)", () -> {
            final int W = 64, H = 48;
            ImageReader reader = ImageReader.newInstance(W, H, ImageFormat.YUV_420_888, 3);
            ImageWriter writer = ImageWriter.newInstance(reader.getSurface(), 2, ImageFormat.YUV_420_888);
            Image in = writer.dequeueInputImage();
            Image.Plane[] ip = in.getPlanes();
            eq("planes", ip.length, 3);
            String lay = "Y " + ip[0].getPixelStride() + "/" + ip[0].getRowStride() + " Cb " + ip[1].getPixelStride() + "/" + ip[1].getRowStride()
                    + " Cr " + ip[2].getPixelStride() + "/" + ip[2].getRowStride();
            for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) ip[0].getBuffer().put(y * ip[0].getRowStride() + x * ip[0].getPixelStride(), (byte) (x + y));
            for (int y = 0; y < H / 2; y++) for (int x = 0; x < W / 2; x++) {
                ip[1].getBuffer().put(y * ip[1].getRowStride() + x * ip[1].getPixelStride(), (byte) (0x40 + x));
                ip[2].getBuffer().put(y * ip[2].getRowStride() + x * ip[2].getPixelStride(), (byte) (0x80 + y));
            }
            writer.queueInputImage(in);
            Image out = waitImage(reader);
            Image.Plane[] op = out.getPlanes();
            for (int y = 0; y < H; y += 7) for (int x = 0; x < W; x += 5) {
                int got = op[0].getBuffer().get(y * op[0].getRowStride() + x * op[0].getPixelStride()) & 0xff;
                if (got != ((x + y) & 0xff)) throw new AssertionError("Y(" + x + "," + y + ") = " + got);
            }
            for (int y = 0; y < H / 2; y += 3) for (int x = 0; x < W / 2; x += 4) {
                int cb = op[1].getBuffer().get(y * op[1].getRowStride() + x * op[1].getPixelStride()) & 0xff;
                int cr = op[2].getBuffer().get(y * op[2].getRowStride() + x * op[2].getPixelStride()) & 0xff;
                if (cb != 0x40 + x || cr != 0x80 + y) throw new AssertionError("C(" + x + "," + y + ") cb=" + cb + " cr=" + cr);
            }
            out.close();
            writer.close();
            reader.close();
            return lay;
        });

        System.out.println("DONE fails=" + fails);
        OUT.append("DONE fails=").append(fails).append('\n');
        flush();
        System.exit(fails == 0 ? 0 : 1);
    }
}
