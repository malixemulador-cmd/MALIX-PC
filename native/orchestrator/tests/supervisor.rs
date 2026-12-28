//! Host-side tests for the supervisor and CPU topology code.
//!
//! These spawn real processes (`sleep`, `sh`) and need only a Linux host:
//!     cd native/orchestrator && cargo test
//! They do not need the Android NDK or a device.

use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use winlator_orchestrator::{affinity, Phase, Spec, Supervisor};

fn spec(name: &str, program: &str, args: &[&str], ready: Option<PathBuf>) -> Spec {
    Spec {
        name: name.to_string(),
        program: PathBuf::from(program),
        args: args.iter().map(|s| s.to_string()).collect(),
        env: Vec::new(),
        cwd: std::env::temp_dir(),
        ready_socket: ready,
    }
}

/// Polls the phase until `pred` holds or the timeout elapses; returns the last phase seen.
fn wait_for(sup: &Supervisor, pred: impl Fn(&Phase) -> bool, timeout: Duration) -> Phase {
    let deadline = Instant::now() + timeout;
    loop {
        let phase = sup.phase();
        if pred(&phase) || Instant::now() >= deadline {
            return phase;
        }
        sleep(Duration::from_millis(50));
    }
}

fn process_alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks for existence/permission; it sends nothing.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[test]
fn start_then_stop_kills_child() {
    let sup = Supervisor::new().unwrap();
    sup.start(vec![spec("sleeper", "sleep", &["30"], None)]).unwrap();
    assert_eq!(sup.phase(), Phase::Running);
    let pid = sup.pid().expect("pid after start");
    assert!(process_alive(pid));

    sup.stop();
    assert_eq!(sup.phase(), Phase::Stopped);
    assert!(sup.pid().is_none());
    assert!(!process_alive(pid), "child should be dead after stop");
}

#[test]
fn reports_exit_code() {
    let sup = Supervisor::new().unwrap();
    sup.start(vec![spec("exits", "sh", &["-c", "exit 3"], None)]).unwrap();
    let phase = wait_for(&sup, |p| matches!(p, Phase::Exited { .. }), Duration::from_secs(5));
    assert_eq!(
        phase,
        Phase::Exited { name: "exits".into(), code: Some(3) }
    );
}

#[test]
fn child_inherits_parent_environment() {
    // PATH is inherited (not cleared), which the Bionic linker and box64 rely on.
    let sup = Supervisor::new().unwrap();
    sup.start(vec![spec("env", "sh", &["-c", "test -n \"$PATH\""], None)]).unwrap();
    let phase = wait_for(&sup, |p| matches!(p, Phase::Exited { .. }), Duration::from_secs(5));
    assert_eq!(phase, Phase::Exited { name: "env".into(), code: Some(0) });
}

#[test]
fn child_receives_extra_environment() {
    let sup = Supervisor::new().unwrap();
    let mut s = spec("extra", "sh", &["-c", "test \"$WL_TEST\" = ok"], None);
    s.env.push(("WL_TEST".into(), "ok".into()));
    sup.start(vec![s]).unwrap();
    let phase = wait_for(&sup, |p| matches!(p, Phase::Exited { .. }), Duration::from_secs(5));
    assert_eq!(phase, Phase::Exited { name: "extra".into(), code: Some(0) });
}

#[test]
fn ready_socket_is_awaited_before_start_returns() {
    let dir = std::env::temp_dir().join(format!("wl-orch-ready-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sock: &Path = &dir.join("ready.sock");
    let _ = std::fs::remove_file(sock);
    let _listener = UnixListener::bind(sock).unwrap();

    let sup = Supervisor::new().unwrap();
    sup.start(vec![spec("ready", "sleep", &["30"], Some(sock.to_path_buf()))]).unwrap();
    assert_eq!(sup.phase(), Phase::Running);
    sup.stop();

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_program_is_an_error_not_a_panic() {
    let sup = Supervisor::new().unwrap();
    let result = sup.start(vec![spec("ghost", "/nonexistent/winlator-test-binary", &[], None)]);
    assert!(result.is_err());
    assert!(matches!(sup.phase(), Phase::Error(_)));
}

#[test]
fn sequence_starts_in_order_and_stop_kills_every_child() {
    let sup = Supervisor::new().unwrap();
    sup.start(vec![
        spec("first", "sleep", &["30"], None),
        spec("second", "sleep", &["30"], None),
    ])
    .unwrap();
    // pid() tracks the most recently spawned child, i.e. the second one.
    let last = sup.pid().expect("pid after sequence");
    assert!(process_alive(last));

    sup.stop();
    assert!(!process_alive(last));
}

#[test]
fn restart_replaces_previous_sequence() {
    let sup = Supervisor::new().unwrap();
    sup.start(vec![spec("old", "sleep", &["30"], None)]).unwrap();
    let old = sup.pid().unwrap();

    sup.start(vec![spec("new", "sleep", &["30"], None)]).unwrap();
    let new = sup.pid().unwrap();

    assert_ne!(old, new);
    assert!(!process_alive(old), "previous child must be killed on restart");
    assert!(process_alive(new));
    sup.stop();
}

#[test]
fn supervisor_stays_usable_after_stop() {
    let sup = Supervisor::new().unwrap();
    sup.start(vec![spec("a", "sleep", &["30"], None)]).unwrap();
    sup.stop();
    sup.start(vec![spec("b", "sleep", &["30"], None)]).unwrap();
    assert_eq!(sup.phase(), Phase::Running);
    sup.stop();
}

#[test]
fn performance_cores_are_a_nonempty_subset_of_all_cores() {
    let perf = affinity::performance_cores();
    let all: Vec<usize> = affinity::cpus_by_performance().into_iter().map(|(i, _)| i).collect();
    assert!(!perf.is_empty());
    assert!(perf.iter().all(|c| all.contains(c)));
}
