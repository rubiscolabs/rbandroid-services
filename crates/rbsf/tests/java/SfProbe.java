import android.view.SurfaceControl;

/** Drives the real libgui through the framework's SurfaceControl (JNI -> libgui -> our SurfaceFlinger). */
public class SfProbe {
    public static void main(String[] a) throws Exception {
        StringBuilder out = new StringBuilder();
        SurfaceControl root = new SurfaceControl.Builder().setName("rbsf-root").setBufferSize(0, 0).build();
        SurfaceControl child = new SurfaceControl.Builder().setName("rbsf-child").setBufferSize(100, 100).setParent(root).build();
        out.append("created valid=").append(root.isValid()).append(' ').append(child.isValid()).append('\n');
        SurfaceControl.Transaction t = new SurfaceControl.Transaction();
        t.setLayer(root, 7).setPosition(root, 10f, 20f).setAlpha(root, 0.5f).setVisibility(root, true)
         .setCrop(root, new android.graphics.Rect(0, 0, 400, 300))
         .setVisibility(child, true).setScale(child, 2f, 2f);
        t.apply();
        Thread.sleep(500);
        // a second transaction: reparent and hide
        new SurfaceControl.Transaction().setVisibility(child, false).reparent(child, null).apply();
        out.append("applied\n");
        child.release();
        root.release();
        java.io.FileWriter w = new java.io.FileWriter("/data/out/sfprobe.txt");
        w.write(out.toString());
        w.close();
        System.exit(0);
    }
}
