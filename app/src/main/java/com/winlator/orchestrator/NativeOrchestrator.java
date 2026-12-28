package com.winlator.orchestrator;

import com.winlator.core.EnvVars;

/**
 * JNI facade over the Rust orchestrator (native/orchestrator).
 *
 * Each group owns one supervisor. Groups are independent: stopping one never stops another.
 * If the native library is missing (not yet built), {@link #isAvailable()} returns false and
 * callers must use their legacy {@code ProcessHelper} path.
 */
public final class NativeOrchestrator {
    public static final int OK = 0;
    public static final int ERR_NOT_INIT = -1;
    public static final int ERR_INVALID = -2;
    public static final int ERR_INTERNAL = -3;
    public static final int ERR_PANIC = -4;

    public static final int GROUP_PULSEAUDIO = 0;
    public static final int GROUP_GUEST = 1;

    private static final boolean AVAILABLE;

    static {
        boolean loaded;
        try {
            System.loadLibrary("winlator_orchestrator");
            loaded = true;
        } catch (UnsatisfiedLinkError e) {
            loaded = false;
        }
        AVAILABLE = loaded;
    }

    private NativeOrchestrator() {}

    public static boolean isAvailable() {
        return AVAILABLE;
    }

    public static native int nativeInit(int group);

    public static native int nativeStart(int group, String names, String programs, String args,
                                         String envs, String cwds, String readySockets);

    public static native int nativeStop(int group);

    public static native String nativeStatus(int group);

    public static native int nativePinPerformanceCores(int pid);

    /** PID of the group's most recently started process, or 0 if none. */
    public static native int nativeGetPid(int group);

    /**
     * Starts a single process in a group. Arguments and environment are joined here into the
     * wire format expected by {@link #nativeStart}.
     */
    public static int startSingle(int group, String name, String program, String[] args,
                                  EnvVars envVars, String cwd, String readySocket) {
        StringBuilder argStr = new StringBuilder();
        for (int i = 0; i < args.length; i++) {
            if (i > 0) argStr.append('\u001f');
            argStr.append(args[i]);
        }

        StringBuilder envStr = new StringBuilder();
        boolean first = true;
        for (String key : envVars) {
            if (!first) envStr.append('\u001e');
            first = false;
            envStr.append(key).append('=').append(envVars.get(key));
        }

        return nativeStart(group, name, program, argStr.toString(), envStr.toString(),
            cwd, readySocket == null ? "" : readySocket);
    }
}
