//! Ferry core: LAN device discovery, secure transport, and the clipboard /
//! file / folder sync engine. The `ferry` binary drives this from a tray UI.

pub mod clipboard;
pub mod config;
pub mod crypto;
pub mod delta;
pub mod device;
pub mod dragdrop;
pub mod dragsynth;
pub mod dropfolder;
pub mod discovery;
pub mod engine;
mod error;
pub mod kvm;
pub mod logging;
pub mod protocol;
pub mod screen;
pub mod screen_h264;
pub mod shellext;
pub mod ssh;
pub mod transport;
pub mod winclip;

pub use config::{Config, Relationship};
pub use device::{DeviceId, DeviceInfo};
pub use protocol::KvmEdge;
pub use engine::{
    start, Engine, EngineCommand, EngineEvent, EngineEvents, EngineHandle, RemoteInput,
};
pub use error::{Error, Result};
pub use logging::{init_logging, log_dir};
pub use shellext::{is_registered, register_send_menu, unregister_send_menu};
