//! Process supervisor: runs guest-side processes (PulseAudio, wineserver, box64/wine)
//! in a fixed order, waits on real readiness signals instead of sleeping, and never
//! leaves orphans behind.
//!
//! Design notes:
//! - All spawning happens on one dedicated thread that lives as long as the supervisor.
//!   `PR_SET_PDEATHSIG` is bound to the *spawning thread*, so tying it to a short-lived
//!   thread would kill children prematurely. Keeping one long-lived owner avoids that.
//! - `start` and `stop` are synchronous: they return once the thread has finished the
//!   requested work, so the Java side can rely on the phase it observes afterwards.
//! - Each child runs in its own process group so a stop can signal the whole tree.
//! - The child inherits the parent environment (as `ProcessBuilder` did before); callers
//!   add or override variables on top of it.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::VecDeque;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const READY_TIMEOUT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const TICK: Duration = Duration::from_millis(250);

/// Description of one child process.
#[derive(Clone, Debug)]
pub struct Spec {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Variables added on top of the inherited environment.
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    /// Unix socket whose acceptance means the child is ready. `None` = no wait.
    pub ready_socket: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Starting(String),
    Running,
    Exited { name: String, code: Option<i32> },
    Stopped,
    Error(String),
}

enum Cmd {
    Start(Vec<Spec>, Sender<Result<(), String>>),
    Stop(Sender<()>),
    Shutdown,
}

/// Handle to the supervisor thread.
pub struct Supervisor {
    tx: Sender<Cmd>,
    phase: Arc<Mutex<Phase>>,
    /// PID of the most recently spawned child; 0 when nothing is running.
    last_pid: Arc<AtomicU32>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Supervisor {
    pub fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let phase = Arc::new(Mutex::new(Phase::Idle));
        let last_pid = Arc::new(AtomicU32::new(0));
        let thread_phase = Arc::clone(&phase);
        let thread_pid = Arc::clone(&last_pid);
        let handle = thread::Builder::new()
            .name("orchestrator".into())
            .spawn(move || run(rx, thread_phase, thread_pid))
            .context("failed to spawn orchestrator thread")?;
        Ok(Self {
            tx,
            phase,
            last_pid,
            thread: Mutex::new(Some(handle)),
        })
    }

    /// PID of the most recently started child, if one is running.
    pub fn pid(&self) -> Option<u32> {
        match self.last_pid.load(Ordering::SeqCst) {
            0 => None,
            pid => Some(pid),
        }
    }

    /// Starts a sequence, replacing any sequence still running. Blocks until every child
    /// has been spawned and, where requested, reported ready.
    pub fn start(&self, specs: Vec<Spec>) -> Result<()> {
        if specs.is_empty() {
            bail!("no processes to start");
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(Cmd::Start(specs, reply_tx))
            .map_err(|_| anyhow!("orchestrator thread is not running"))?;
        match reply_rx.recv() {
            Ok(Ok(())) => Ok(()),
            Ok(Err(msg)) => Err(anyhow!(msg)),
            Err(_) => Err(anyhow!("orchestrator thread exited")),
        }
    }

    /// Kills every managed process group. Blocks until done. The supervisor stays usable.
    pub fn stop(&self) {
        let (reply_tx, reply_rx) = mpsc::channel();
        if self.tx.send(Cmd::Stop(reply_tx)).is_ok() {
            let _ = reply_rx.recv();
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
            .lock()
            .map(|p| p.clone())
            .unwrap_or_else(|_| Phase::Error("phase lock poisoned".into()))
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Shutdown);
        if let Ok(mut guard) = self.thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

fn set_phase(phase: &Mutex<Phase>, value: Phase) {
    if let Ok(mut p) = phase.lock() {
        *p = value;
    }
}

fn run(rx: Receiver<Cmd>, phase: Arc<Mutex<Phase>>, last_pid: Arc<AtomicU32>) {
    // Children currently alive, in start order. Stopped in reverse.
    let mut children: VecDeque<(String, Child)> = VecDeque::new();
    loop {
        match rx.recv_timeout(TICK) {
            Ok(Cmd::Start(specs, reply)) => {
                kill_all(&mut children);
                let result = start_sequence(&specs, &mut children, &phase, &last_pid);
                if let Err(e) = &result {
                    kill_all(&mut children);
                    set_phase(&phase, Phase::Error(format!("{e:#}")));
                }
                let _ = reply.send(result.map_err(|e| format!("{e:#}")));
            }
            Ok(Cmd::Stop(reply)) => {
                kill_all(&mut children);
                last_pid.store(0, Ordering::SeqCst);
                set_phase(&phase, Phase::Stopped);
                let _ = reply.send(());
            }
            Ok(Cmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                kill_all(&mut children);
                last_pid.store(0, Ordering::SeqCst);
                set_phase(&phase, Phase::Stopped);
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        reap(&mut children, &phase);
    }
}

fn start_sequence(
    specs: &[Spec],
    children: &mut VecDeque<(String, Child)>,
    phase: &Mutex<Phase>,
    last_pid: &AtomicU32,
) -> Result<()> {
    for spec in specs {
        set_phase(phase, Phase::Starting(spec.name.clone()));
        let child = spawn(spec).with_context(|| format!("spawning {}", spec.name))?;
        last_pid.store(child.id(), Ordering::SeqCst);
        children.push_back((spec.name.clone(), child));
        if let Some(sock) = &spec.ready_socket {
            wait_ready(sock).with_context(|| format!("{} did not become ready", spec.name))?;
        }
    }
    set_phase(phase, Phase::Running);
    Ok(())
}

fn spawn(spec: &Spec) -> Result<Child> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(&spec.cwd)
        .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Own process group: a stop signals the whole tree with kill(-pgid).
        .process_group(0);

    // SAFETY: the closure runs between fork and exec and only calls async-signal-safe
    // functions (prctl, getppid, _exit).
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Race guard: if the parent already died before prctl took effect, exit now.
            if libc::getppid() == 1 {
                libc::_exit(1);
            }
            Ok(())
        });
    }
    cmd.spawn().map_err(Into::into)
}

/// Polls until the socket accepts a connection, or the timeout elapses.
fn wait_ready(sock: &PathBuf) -> Result<()> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if UnixStream::connect(sock).is_ok() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("timeout waiting for {}", sock.display());
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// Removes exited children and records the exit in the phase.
fn reap(children: &mut VecDeque<(String, Child)>, phase: &Mutex<Phase>) {
    let mut i = 0;
    while i < children.len() {
        let exited = match children[i].1.try_wait() {
            Ok(Some(status)) => Some(status.code()),
            Ok(None) => None,
            Err(_) => Some(None),
        };
        if let Some(code) = exited {
            let (name, _) = children.remove(i).expect("index in range");
            set_phase(phase, Phase::Exited { name, code });
        } else {
            i += 1;
        }
    }
}

/// Kills children in reverse start order, signalling each process group.
fn kill_all(children: &mut VecDeque<(String, Child)>) {
    while let Some((_, mut child)) = children.pop_back() {
        let pgid = child.id() as libc::pid_t;
        // SAFETY: a negative pid addresses the process group created in spawn().
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
        let _ = child.kill();
        let _ = child.wait();
    }
}
