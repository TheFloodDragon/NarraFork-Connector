package dev.narrafork.connector;

import java.nio.charset.StandardCharsets;
import java.util.Arrays;

/** Run with -Xcheck:jni, the compiled production Kotlin CoreBindings and the host fixture. */
public final class JniHost {
    private static void check(boolean ok) { if (!ok) throw new AssertionError(); }
    private static void rejected(Runnable fn) {
        try { fn.run(); } catch (IllegalStateException expected) { return; }
        throw new AssertionError("expected JNI failure");
    }
    private static byte[] text(String s) { return s.getBytes(StandardCharsets.UTF_8); }
    public static void main(String[] args) {
        System.load(args[0]);
        CoreBindings core = CoreBindings.INSTANCE;
        long plain = core.open(text("/private/nf"), null); check(plain == 41);
        core.close(plain);
        check(core.open(text("/private/nf"), new byte[31]) == 0);
        byte[] key = new byte[32]; key[31] = (byte)255;
        long h = core.open(text("/private/nf"), key); check(h == 41);
        try {
            byte[] sample = text("{\"name\":\"\u4e2d\ud83d\ude42\"}");
            for (int i=0; i<32; i++) check(Arrays.equals(sample,core.request(h,sample)));
            check(Arrays.equals(text("trusted"),core.nativeRequest(h,sample)));
            String server = "a".repeat(32);
            for (String body : new String[]{
                    "\"op\":\"reader.open\",\"narratorId\":\"story\",\"manual\":false",
                    "\"op\":\"reader.preview\",\"narratorId\":\"story\",\"paneHandle\":9007199254740991,\"beforeSeq\":4",
                    "\"op\":\"reader.release\",\"narratorId\":\"story\",\"paneHandle\":9007199254740991",
                    "\"op\":\"reader.recent\"", "\"op\":\"reader.forget\"", "\"op\":\"service.status\""}) {
                byte[] command = text("{\"serverId\":\""+server+"\","+body+"}");
                check(Arrays.equals(command,core.request(h,command)));
            }
            for (String allow : new String[]{"true", "false"}) {
                byte[] consent = text("{\"op\":\"service.streaming\",\"serverId\":\""+server+"\",\"authEpoch\":7,\"allow\":"+allow+"}");
                check(Arrays.equals(text("trusted"),core.nativeRequest(h,consent)));
            }
            rejected(() -> core.request(h,text("NULL")));
            rejected(() -> core.request(h,new byte[]{65,0,66}));
            rejected(() -> core.request(h,new byte[32769]));
            byte[] id = text("a".repeat(32));
            check(core.authenticate(h,id,7,new byte[]{97},new byte[]{65,0,66},true)==1);
            check(core.authenticate(h,id,7,new byte[]{97},new byte[]{65,0,66},false)<0);
            check(core.mfa(h,id,7,2,new byte[]{42},true)==0);
            check(core.mfa(h,id,7,258,new byte[]{42},true)<0);
            check(core.restore(h,id,7,new byte[]{42},true)==0);
            check(core.cacheKey(h,id,7,key,true)==0);
            check(Arrays.equals(core.copySession(h,id,7,true),new byte[]{0,(byte)255}));
            check(core.copySession(h,id,7,false)==null); check(core.copySession(h,id,-1,true)==null);
            check(Arrays.equals(core.copyProxyCredentials(h),new byte[]{1,117,112}));
            check(core.copyProxyCredentials(-1)==null);
        } finally { core.close(h); }
        System.out.println("host JNI bridge contract passed (fixture, not Android)");
    }
}
