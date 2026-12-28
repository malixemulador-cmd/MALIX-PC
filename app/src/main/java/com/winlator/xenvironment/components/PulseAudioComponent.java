package com.winlator.xenvironment.components;

import android.content.Context;
import android.os.Process;

import com.winlator.contentdialog.AudioDriverConfigDialog;
import com.winlator.core.EnvVars;
import com.winlator.core.FileUtils;
import com.winlator.core.ProcessHelper;
import com.winlator.orchestrator.NativeOrchestrator;
import com.winlator.xconnector.UnixSocketConfig;
import com.winlator.xenvironment.EnvironmentComponent;

import java.io.File;

public class PulseAudioComponent extends EnvironmentComponent {
    private final UnixSocketConfig socketConfig;
    private static int pid = -1;
    private static boolean nativeRunning = false;
    private float volume = AudioDriverConfigDialog.DEFAULT_VOLUME;
    private byte performanceMode = AudioDriverConfigDialog.DEFAULT_PERFORMANCE_MODE;
    private static final Object lock = new Object();

    public PulseAudioComponent(UnixSocketConfig socketConfig) {
        this.socketConfig = socketConfig;
    }

    @Override
    public void start() {
        synchronized (lock) {
            stop();
            Launch launch = prepare();
            if (NativeOrchestrator.isAvailable()) {
                NativeOrchestrator.nativeInit(NativeOrchestrator.GROUP_PULSEAUDIO);
                int rc = NativeOrchestrator.startSingle(NativeOrchestrator.GROUP_PULSEAUDIO,
                    "pulseaudio", launch.program, launch.args, launch.envVars,
                    launch.workingDir.getPath(), null);
                if (rc == NativeOrchestrator.OK) {
                    nativeRunning = true;
                    return;
                }
            }
            // Legacy path: used when the native library is missing or the orchestrator failed.
            pid = ProcessHelper.exec(launch.program+" "+String.join(" ", launch.args),
                launch.envVars, launch.workingDir);
        }
    }

    @Override
    public void stop() {
        synchronized (lock) {
            if (nativeRunning) {
                NativeOrchestrator.nativeStop(NativeOrchestrator.GROUP_PULSEAUDIO);
                nativeRunning = false;
            }
            if (pid != -1) {
                Process.killProcess(pid);
                pid = -1;
            }
        }
    }

    public float getVolume() {
        return volume;
    }

    public void setVolume(float volume) {
        this.volume = volume;
    }

    public int getPerformanceMode() {
        return performanceMode;
    }

    public void setPerformanceMode(int performanceMode) {
        this.performanceMode = (byte)performanceMode;
    }

    /** Everything needed to launch PulseAudio, shared by the native and legacy paths. */
    private static final class Launch {
        String program;
        String[] args;
        EnvVars envVars;
        File workingDir;
    }

    private Launch prepare() {
        Context context = environment.getContext();
        String nativeLibraryDir = context.getApplicationInfo().nativeLibraryDir;
        File workingDir = new File(context.getFilesDir(), "/pulseaudio");
        if (!workingDir.isDirectory()) {
            workingDir.mkdirs();
            FileUtils.chmod(workingDir, 0771);
        }

        File configFile = new File(workingDir, "default.pa");
        FileUtils.writeString(configFile, String.join("\n",
            "load-module module-native-protocol-unix auth-anonymous=1 auth-cookie-enabled=0 socket=\""+socketConfig.path+"\"",
            "load-module module-aaudio-sink volume="+volume+" performance_mode="+performanceMode,
            "set-default-sink AAudioSink"
        ));

        File modulesDir = new File(workingDir, "modules");
        EnvVars envVars = new EnvVars();
        envVars.put("LD_LIBRARY_PATH", "/system/lib64:"+nativeLibraryDir+":"+modulesDir);
        envVars.put("HOME", workingDir);
        envVars.put("TMPDIR", environment.getTmpDir());

        Launch launch = new Launch();
        launch.program = nativeLibraryDir+"/libpulseaudio.so";
        launch.args = new String[] {
            "--system=false",
            "--disable-shm=true",
            "--fail=false",
            "-n", "--file=default.pa",
            "--daemonize=false",
            "--use-pid-file=false",
            "--exit-idle-time=-1"
        };
        launch.envVars = envVars;
        launch.workingDir = workingDir;
        return launch;
    }
}
