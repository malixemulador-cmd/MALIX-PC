//! Winlator native orchestrator.
//!
//! Responsibilities (the X11 server stays in Java, see `xserver/XServer.java`):
//! - PulseAudio lifecycle (`supervisor`)
//! - box64 / wine lifecycle with ordered start and readiness via Unix sockets (`supervisor`)
//! - Orphan cleanup (`PR_SET_PDEATHSIG` + process groups)
//! - CPU affinity for guest processes on big.LITTLE SoCs (`affinity`)
//! - JNI surface for the Android side (`jni_bridge`)

pub mod affinity;
pub mod supervisor;
pub mod jni_bridge;

pub use supervisor::{Phase, Spec, Supervisor};
