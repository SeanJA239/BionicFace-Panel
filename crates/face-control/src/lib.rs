//! BionicFace control core, independent of any UI.
//!
//! [`ControlService`] owns the 100 Hz heartbeat to the Pi executor. Hosts (the
//! Tauri panel, the `face-ctl` CLI) only call its methods.

mod arbiter;
mod config;
mod control;
mod coupling;
mod library;
mod protocol;
mod session_log;

pub use config::{load as load_config, FaceConfig, MotorChannel, MOTOR_COUNT};
pub use control::{ControlService, PlaybackStatus, RuntimeState, TransportStatus};
pub use coupling::{ChannelCoupling, Coupling, CouplingMode, CouplingRole};
pub use library::{LibrarySummary, SequenceSummary};
pub use protocol::{Source, UdpControlFrame};
pub use session_log::{AlgorithmReleaseReason, SessionInfo};
