//! JNI entry points for `com.winlator.orchestrator.NativeOrchestrator`.
//!
//! Every exported function is wrapped in `catch_unwind` so a Rust panic becomes an error
//! code instead of unwinding across the FFI boundary (which would crash the JVM).
//!
//! The API is organised in *groups*: each group owns one supervisor thread. Group 0 is
//! PulseAudio, group 1 is the guest program. Stopping one group never touches the other.
//!
//! Lists cross the boundary as NUL-separated strings, one entry per process, in start order.
//! Inside one entry: arguments are separated by `\x1f`, environment pairs by `\x1e`.

use crate::affinity;
use crate::supervisor::{Phase, Spec, Supervisor};
use jni::objects::{JClass, JString};
use jni::sys::{jint, jstring};
use jni::JNIEnv;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

pub const OK: jint = 0;
pub const ERR_NOT_INIT: jint = -1;
pub const ERR_INVALID: jint = -2;
pub const ERR_INTERNAL: jint = -3;
pub const ERR_PANIC: jint = -4;

static GROUPS: OnceLock<Mutex<HashMap<jint, Supervisor>>> = OnceLock::new();

fn table() -> &'static Mutex<HashMap<jint, Supervisor>> {
    GROUPS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn read_string(env: &mut JNIEnv, s: &JString) -> Option<String> {
    if s.is_null() {
        return None;
    }
    env.get_string(s).ok().map(|j| j.into())
}

/// Splits a NUL-separated list. Empty input yields an empty list.
fn split_nul(s: &str) -> Vec<String> {
    if s.is_empty() {
        Vec::new()
    } else {
        s.split('\0').map(str::to_owned).collect()
    }
}

/// Parses `K=V` pairs separated by `\x1e`.
fn parse_env(s: &str) -> Vec<(String, String)> {
    s.split('\x1e')
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_owned(), v.to_owned())))
        .collect()
}

/// `nativeInit(group)`: creates the group's supervisor thread. Idempotent.
#[no_mangle]
pub extern "system" fn Java_com_winlator_orchestrator_NativeOrchestrator_nativeInit(
    _env: JNIEnv,
    _class: JClass,
    group: jint,
) -> jint {
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(mut map) = table().lock() else {
            return ERR_INTERNAL;
        };
        if map.contains_key(&group) {
            return OK;
        }
        match Supervisor::new() {
            Ok(s) => {
                map.insert(group, s);
                OK
            }
            Err(_) => ERR_INTERNAL,
        }
    }))
    .unwrap_or(ERR_PANIC)
}

/// `nativeStart(group, names, programs, args, envs, cwds, readySockets)`
///
/// Blocks until every process in the group is spawned and ready (or fails).
/// An empty `readySockets` entry means "no readiness check" for that process.
#[no_mangle]
pub extern "system" fn Java_com_winlator_orchestrator_NativeOrchestrator_nativeStart(
    mut env: JNIEnv,
    _class: JClass,
    group: jint,
    names: JString,
    programs: JString,
    args: JString,
    envs: JString,
    cwds: JString,
    ready: JString,
) -> jint {
    let strings = (|| {
        Some((
            read_string(&mut env, &names)?,
            read_string(&mut env, &programs)?,
            read_string(&mut env, &args)?,
            read_string(&mut env, &envs)?,
            read_string(&mut env, &cwds)?,
            read_string(&mut env, &ready)?,
        ))
    })();
    let Some((names, programs, args, envs, cwds, ready)) = strings else {
        return ERR_INVALID;
    };

    catch_unwind(AssertUnwindSafe(move || {
        let names = split_nul(&names);
        let programs = split_nul(&programs);
        let args = split_nul(&args);
        let envs = split_nul(&envs);
        let cwds = split_nul(&cwds);
        let ready = split_nul(&ready);

        if names.is_empty() || names.len() != programs.len() || names.len() != cwds.len() {
            return ERR_INVALID;
        }

        let specs: Vec<Spec> = (0..names.len())
            .map(|i| Spec {
                name: names[i].clone(),
                program: PathBuf::from(&programs[i]),
                args: args
                    .get(i)
                    .map(|a| a.split('\x1f').filter(|s| !s.is_empty()).map(str::to_owned).collect())
                    .unwrap_or_default(),
                env: envs.get(i).map(|e| parse_env(e)).unwrap_or_default(),
                cwd: PathBuf::from(&cwds[i]),
                ready_socket: ready.get(i).filter(|s| !s.is_empty()).map(PathBuf::from),
            })
            .collect();

        let Ok(map) = table().lock() else {
            return ERR_INTERNAL;
        };
        match map.get(&group) {
            Some(sup) => match sup.start(specs) {
                Ok(()) => OK,
                Err(_) => ERR_INTERNAL,
            },
            None => ERR_NOT_INIT,
        }
    }))
    .unwrap_or(ERR_PANIC)
}

/// `nativeStop(group)`: kills the group's processes, in reverse start order. Blocks until done.
#[no_mangle]
pub extern "system" fn Java_com_winlator_orchestrator_NativeOrchestrator_nativeStop(
    _env: JNIEnv,
    _class: JClass,
    group: jint,
) -> jint {
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(map) = table().lock() else {
            return ERR_INTERNAL;
        };
        if let Some(sup) = map.get(&group) {
            sup.stop();
        }
        OK
    }))
    .unwrap_or(ERR_PANIC)
}

/// `nativeStatus(group)`: `idle`, `starting:<name>`, `running`, `exited:<name>:<code>`,
/// `stopped`, `error:<msg>`, or `uninitialised`.
#[no_mangle]
pub extern "system" fn Java_com_winlator_orchestrator_NativeOrchestrator_nativeStatus<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    group: jint,
) -> jstring {
    let text = catch_unwind(AssertUnwindSafe(|| {
        let map = table().lock().ok()?;
        let phase = map.get(&group)?.phase();
        Some(match phase {
            Phase::Idle => "idle".to_owned(),
            Phase::Starting(n) => format!("starting:{n}"),
            Phase::Running => "running".to_owned(),
            Phase::Exited { name, code } => format!("exited:{name}:{}", code.unwrap_or(-1)),
            Phase::Stopped => "stopped".to_owned(),
            Phase::Error(e) => format!("error:{e}"),
        })
    }))
    .ok()
    .flatten()
    .unwrap_or_else(|| "uninitialised".to_owned());

    env.new_string(text)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// `nativeGetPid(group)`: PID of the group's most recently started process, or 0 if none.
#[no_mangle]
pub extern "system" fn Java_com_winlator_orchestrator_NativeOrchestrator_nativeGetPid(
    _env: JNIEnv,
    _class: JClass,
    group: jint,
) -> jint {
    catch_unwind(AssertUnwindSafe(|| {
        let Ok(map) = table().lock() else {
            return 0;
        };
        map.get(&group)
            .and_then(|s| s.pid())
            .map(|p| p as jint)
            .unwrap_or(0)
    }))
    .unwrap_or(ERR_PANIC)
}

/// `nativePinPerformanceCores(pid)`: pins a process to the fastest CPU cluster.
#[no_mangle]
pub extern "system" fn Java_com_winlator_orchestrator_NativeOrchestrator_nativePinPerformanceCores(
    _env: JNIEnv,
    _class: JClass,
    pid: jint,
) -> jint {
    catch_unwind(AssertUnwindSafe(|| {
        if pid <= 0 {
            return ERR_INVALID;
        }
        match affinity::pin_to_performance(pid as u32) {
            Ok(_) => OK,
            Err(_) => ERR_INTERNAL,
        }
    }))
    .unwrap_or(ERR_PANIC)
}
