import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.PixelFormat;
import android.view.Surface;
import android.view.SurfaceControl;

import java.io.FileWriter;

/**
 * The producer side of a window without a window manager: a SurfaceControl (a layer created through the real libgui at OUR
 * SurfaceFlinger server), a Surface on it (a BLASTBufferQueue: dequeueBuffer allocates through Gralloc5 -> our allocator),
 * Surface.lockCanvas -> draw -> unlockCanvasAndPost: libgui queues the buffer and sends setTransactionState with the
 * GraphicBuffer (our native_handle) to rbsf, whose Host prints what it received (examples/gralloc_sf_smoke.rs).
 */
public class SfBufferProbe {
    public static void main(String[] a) throws Exception {
        StringBuilder out = new StringBuilder();
        SurfaceControl sc = new SurfaceControl.Builder().setName("gralloc-sf-probe").setBufferSize(64, 48).setFormat(PixelFormat.RGBX_8888).build();
        out.append("surface control valid=").append(sc.isValid()).append('\n');
        Surface s = new Surface(sc);
        out.append("surface valid=").append(s.isValid()).append('\n');
        new SurfaceControl.Transaction().setVisibility(sc, true).setLayer(sc, 5).apply();
        for (int i = 0; i < 3; i++) {
            Canvas c = s.lockCanvas(null);
            c.drawColor(Color.argb(255, 0x10 * (i + 1), 0x66, 0x99));
            s.unlockCanvasAndPost(c);
            Thread.sleep(150);
        }
        out.append("posted 3 frames\n");
        Thread.sleep(500);
        s.release();
        sc.release();
        System.out.println(out);
        try (FileWriter w = new FileWriter("/data/out/sfbufferprobe.txt")) {
            w.write(out.toString());
        } catch (Exception e) {
            // optional
        }
        System.exit(0);
    }
}
