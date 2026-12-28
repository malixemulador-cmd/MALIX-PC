package com.winlator.xenvironment.components;

import android.content.Context;
import android.content.SharedPreferences;
import android.os.Process;

import androidx.preference.PreferenceManager;

import com.winlator.box64.Box64Preset;
import com.winlator.box64.Box64PresetManager;
import com.winlator.core.Callback;
import com.winlator.core.DefaultVersion;
import com.winlator.core.EnvVars;
import com.winlator.core.FileUtils;
import com.winlator.core.GeneralComponents;
import com.winlator.core.LocaleHelper;
import com.winlator.core.ProcessHelper;
import com.winlator.orchestrator.NativeOrchestrator;
import com.winlator.widget.LogView;
import com.winlator.xconnector.UnixSocketConfig;
import com.winlator.xenvironment.EnvironmentComponent;
import com.winlator.xenvironment.RootFS;

import java.io.File;
import java.util.List;

public class GuestProgramLauncherComponent extends EnvironmentComponent {
    private String guestExecutable;
    private static int pid = -1;
    private static boolean nativeRunning = false;
    private static Thread exitWatcher;
    private EnvVars envVars;
    private String box64Preset = Box64Preset.CONSERVATIVE;
    private Callback<Integer> terminationCallback;
    private static final Object lock = new Object();

    @Override
    public void start() {
        synchronized (lock) {
            stop();
            extractBox64File();
            copyDefaultBox64RCFile();
            EnvVars launchEnv = buildEnvVars();
            File rootDir = environment.getRootFS().getRootDir();

            if (NativeOrchestrator.isAvailable()) {
                NativeOrchestrator.nativeInit(NativeOrchestrator.GROUP_GUEST);
                String box64 = rootDir+"/usr/local/bin/box64";
                int rc = NativeOrchestrator.startSingle(NativeOrchestrator.GROUP_GUEST, "guest",
                    box64, ProcessHelper.splitCommand(guestExecutable), launchEnv, rootDir.getPath(), null);
                if (rc == NativeOrchestrator.OK) {
                    nativeRunning = true;
                    pinGuestToPerformanceCores();
                    startExitWatcher();
                    return;
                }
            }
            // Legacy path: used when the native library is missing or the orchestrator failed.
            pid = execLegacy(launchEnv, rootDir);
        }
    }

    @Override
    public void stop() {
        synchronized (lock) {
            if (nativeRunning) {
                NativeOrchestrator.nativeStop(NativeOrchestrator.GROUP_GUEST);
                nativeRunning = false;
                joinExitWatcher();
            }
            if (pid != -1) {
                Process.killProcess(pid);
                pid = -1;
            }
        }
    }

    public Callback<Integer> getTerminationCallback() {
        return terminationCallback;
    }

    public void setTerminationCallback(Callback<Integer> terminationCallback) {
        this.terminationCallback = terminationCallback;
    }

    public String getGuestExecutable() {
        return guestExecutable;
    }

    public void setGuestExecutable(String guestExecutable) {
        this.guestExecutable = guestExecutable;
    }

    public EnvVars getEnvVars() {
        return envVars;
    }

    public void setEnvVars(EnvVars envVars) {
        this.envVars = envVars;
    }

    public String getBox64Preset() {
        return box64Preset;
    }

    public void setBox64Preset(String box64Preset) {
        this.box64Preset = box64Preset;
    }

    private EnvVars buildEnvVars() {
        RootFS rootFS = environment.getRootFS();
        File rootDir = rootFS.getRootDir();

        EnvVars envVars = new EnvVars();
        addBox64EnvVars(envVars);
        LocaleHelper.setEnvVars(envVars);

        envVars.put("HOME", rootDir+RootFS.HOME_PATH);
        envVars.put("USER", RootFS.USER);
        envVars.put("TMPDIR", rootDir+"/tmp");
        envVars.put("DISPLAY", ":0");
        envVars.put("PATH", rootDir+rootFS.getWinePath()+"/bin:"+rootDir+"/usr/local/bin:"+rootDir+"/usr/bin");
        envVars.put("LD_LIBRARY_PATH", rootFS.getLibDir().getPath());
        envVars.put("BOX64_LD_LIBRARY_PATH", rootDir+"/lib/x86_64-linux-gnu");
        envVars.put("ANDROID_SYSVSHM_SERVER", rootDir+UnixSocketConfig.SYSVSHM_SERVER_PATH);

        if (this.envVars != null) envVars.putAll(this.envVars);

        File shmDir = new File(rootDir, "/tmp/shm");
        if (!shmDir.isDirectory()) shmDir.mkdirs();
        return envVars;
    }

    /**
     * Pins the box64 process to the performance cluster. Children created afterwards (wine,
     * the game) inherit the mask. Children that already exist keep the old mask, and a failure
     * here is not fatal: the guest still runs, just without the pin.
     */
    private void pinGuestToPerformanceCores() {
        int guestPid = NativeOrchestrator.nativeGetPid(NativeOrchestrator.GROUP_GUEST);
        if (guestPid > 0) {
            NativeOrchestrator.nativePinPerformanceCores(guestPid);
        }
    }

    private int execLegacy(EnvVars envVars, File rootDir) {
        String command = rootDir+"/usr/local/bin/box64 "+guestExecutable;
        return ProcessHelper.exec(command, envVars, rootDir, (status) -> {
            synchronized (lock) {
                pid = -1;
            }
            if (terminationCallback != null) terminationCallback.call(status);
        });
    }

    /**
     * Watches the native guest group and reports termination through the same callback the
     * legacy path uses. Exits when the group reaches a terminal phase, or when stop() joins it.
     */
    private void startExitWatcher() {
        exitWatcher = new Thread(() -> {
            while (true) {
                String status = NativeOrchestrator.nativeStatus(NativeOrchestrator.GROUP_GUEST);
                if (status.startsWith("exited:")) {
                    int code = parseExitCode(status);
                    reportTermination(code);
                    return;
                }
                if (status.equals("stopped") || status.startsWith("error:")) {
                    reportTermination(-1);
                    return;
                }
                try {
                    Thread.sleep(250);
                } catch (InterruptedException e) {
                    return;
                }
            }
        }, "guest-exit-watcher");
        exitWatcher.setDaemon(true);
        exitWatcher.start();
    }

    private void joinExitWatcher() {
        if (exitWatcher == null) return;
        try {
            exitWatcher.join(2000);
        } catch (InterruptedException ignored) {}
        exitWatcher = null;
    }

    private void reportTermination(int status) {
        if (terminationCallback != null) terminationCallback.call(status);
    }

    /** Parses "exited:<name>:<code>". Returns -1 when the code is absent or malformed. */
    private static int parseExitCode(String status) {
        int last = status.lastIndexOf(':');
        try {
            return Integer.parseInt(status.substring(last + 1));
        } catch (NumberFormatException | StringIndexOutOfBoundsException e) {
            return -1;
        }
    }

    private void extractBox64File() {
        Context context = environment.getContext();
        SharedPreferences preferences = PreferenceManager.getDefaultSharedPreferences(context);
        String box64Version = preferences.getString("box64_version", DefaultVersion.BOX64);
        String currentBox64Version = preferences.getString("current_box64_version", "");

        if (!box64Version.equals(currentBox64Version)) {
            GeneralComponents.extractFile(GeneralComponents.Type.BOX64, context, box64Version, DefaultVersion.BOX64);
            preferences.edit().putString("current_box64_version", box64Version).apply();
        }
    }

    private void copyDefaultBox64RCFile() {
        Context context = environment.getContext();
        RootFS rootFS = environment.getRootFS();
        FileUtils.copy(context, "box64/default.box64rc", new File(rootFS.getRootDir(), "/etc/config.box64rc"));
    }

    private void addBox64EnvVars(EnvVars envVars) {
        Context context = environment.getContext();
        RootFS rootFS = environment.getRootFS();
        SharedPreferences preferences = PreferenceManager.getDefaultSharedPreferences(context);
        int box64Logs = preferences.getInt("box64_logs", 0);
        boolean saveToFile = preferences.getBoolean("save_logs_to_file", false);

        envVars.put("BOX64_NOBANNER", box64Logs >= 1 ? "0" : "1");
        envVars.put("BOX64_DYNAREC", "1");
        envVars.put("BOX64_DYNACACHE", "0");
        envVars.put("BOX64_DYNAREC_NOHOSTEXT", "lrcpc2");

        if (box64Logs >= 1) {
            envVars.put("BOX64_LOG", "1");
            envVars.put("BOX64_DYNAREC_MISSING", "1");

            if (box64Logs == 2) {
                envVars.put("BOX64_SHOWSEGV", "1");
                envVars.put("BOX64_DLSYM_ERROR", "1");
                envVars.put("BOX64_TRACE_FILE", "stderr");

                if (saveToFile) {
                    File parent = (new File(preferences.getString("log_file", LogView.getLogFile().getPath()))).getParentFile();
                    if (parent != null && parent.isDirectory()) {
                        File traceDir = new File(parent, "trace");
                        if (!traceDir.isDirectory()) traceDir.mkdirs();
                        FileUtils.clear(traceDir);

                        envVars.put("BOX64_TRACE_FILE", traceDir+"/box64-%pid.txt");
                    }
                }
            }
        }

        envVars.putAll(Box64PresetManager.getEnvVars(context, box64Preset));

        File box64RCFile = new File(rootFS.getRootDir(), "/etc/config.box64rc");
        envVars.put("BOX64_RCFILE", box64RCFile.getPath());
    }

    @Override
    public void onPause() {
        synchronized (lock) {
            if (pid != -1 || nativeRunning) {
                List<ProcessHelper.PStat> processes = ProcessHelper.getChildProcesses();
                for (int i = processes.size()-1; i >= 0; i--) {
                    ProcessHelper.PStat process = processes.get(i);
                    if (process.guestProcess && process.state != ProcessHelper.PState.STOPPED) {
                        ProcessHelper.suspendProcess(process.pid);
                    }
                }
            }
        }
    }

    @Override
    public void onResume() {
        synchronized (lock) {
            if (pid != -1 || nativeRunning) {
                List<ProcessHelper.PStat> processes = ProcessHelper.getChildProcesses();
                for (int i = 0; i < processes.size(); i++) {
                    ProcessHelper.PStat process = processes.get(i);
                    if (process.guestProcess && process.state == ProcessHelper.PState.STOPPED) {
                        ProcessHelper.resumeProcess(process.pid);
                    }
                }
            }
        }
    }
}
