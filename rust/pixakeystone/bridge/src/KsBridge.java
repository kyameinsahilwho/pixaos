import java.lang.reflect.Method;

/**
 * PixaKeystone bridge to the vendor keystone service (HitvShare.jar, HIDL hwtvmw).
 * Run as root:  CLASSPATH=/data/vendor/pixaks/ksbridge.dex:/system/framework/HitvShare.jar \
 *               app_process / KsBridge <cmd> [args]
 * Commands:
 *   get                      -> getNativeKeystone(int[8])   prints "rc x1 y1 x2 y2 x3 y3 x4 y4"
 *   set x1 y1 x2 y2 x3 y3 x4 y4 -> setNativeKeystone(int[8]) prints "rc"
 *   auto                     -> getAutoKeystone(float[3])    prints "rc roll pitch yaw"
 *   uncalib                  -> getAutoKeystoneUncalib(float[6])
 */
public class KsBridge {
    public static void main(String[] a) throws Exception {
        if (a.length == 0) { System.out.println("usage: get|set x1 y1 x2 y2 x3 y3 x4 y4|auto|uncalib"); return; }
        Class<?> hm = Class.forName("com.hisilicon.android.tvapi.HitvManager");
        Object mgr = hm.getMethod("getInstance").invoke(null);
        Object cus = hm.getMethod("getCusEx").invoke(mgr);
        Class<?> c = Class.forName("com.hisilicon.android.tvapi.CusEx");
        switch (a[0]) {
            case "get": {
                int[] v = new int[8];
                int rc = (Integer) c.getMethod("getNativeKeystone", int[].class).invoke(cus, (Object) v);
                StringBuilder sb = new StringBuilder().append(rc);
                for (int x : v) sb.append(' ').append(x);
                System.out.println(sb);
                break;
            }
            case "set": {
                if (a.length != 9) throw new IllegalArgumentException("set needs 8 ints");
                int[] v = new int[8];
                for (int i = 0; i < 8; i++) v[i] = Integer.parseInt(a[i + 1]);
                int rc = (Integer) c.getMethod("setNativeKeystone", int[].class).invoke(cus, (Object) v);
                System.out.println(rc);
                break;
            }
            case "auto": {
                float[] v = new float[3];
                int rc = (Integer) c.getMethod("getAutoKeystone", float[].class).invoke(cus, (Object) v);
                System.out.println(rc + " " + v[0] + " " + v[1] + " " + v[2]);
                break;
            }
            case "uncalib": {
                float[] v = new float[6];
                int rc = (Integer) c.getMethod("getAutoKeystoneUncalib", float[].class).invoke(cus, (Object) v);
                StringBuilder sb = new StringBuilder().append(rc);
                for (float x : v) sb.append(' ').append(x);
                System.out.println(sb);
                break;
            }
            default: System.out.println("unknown " + a[0]);
        }
    }
}
