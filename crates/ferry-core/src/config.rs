use crate::device::DeviceId;
use crate::protocol::KvmEdge;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const APP_QUALIFIER: &str = "dev";
const APP_ORG: &str = "ferry";
const APP_NAME: &str = "ferry";

/// Persisted configuration for this device.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Stable identity for this device (generated on first run).
    #[serde(default)]
    pub device_id: DeviceId,
    /// Human-friendly name shown to peers (defaults to the hostname).
    pub device_name: String,
    /// Pairing passphrase: only devices sharing it can see each other's data.
    pub room: String,
    /// TCP port to listen on.
    pub port: u16,
    /// How often to poll the clipboard for changes, in milliseconds.
    #[serde(default = "default_poll_ms")]
    pub clipboard_poll_ms: u64,
    /// Directory where received files are saved.
    #[serde(default = "default_download_dir")]
    pub download_dir: PathBuf,
    /// If set, this folder is kept in sync with peers
    /// (one-way per change, last-writer-wins). Folder sync is off when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_dir: Option<PathBuf>,
    /// Devices approved to connect (trust-on-first-use).
    #[serde(default)]
    pub trusted: Vec<TrustEntry>,
    /// Folder-sync ignore rules (substring match on the relative path).
    #[serde(default)]
    pub sync_excludes: Vec<String>,
    /// How many clipboard-history entries to keep.
    #[serde(default = "default_history_limit")]
    pub history_limit: usize,
    /// Enable cross-device mouse/keyboard control (software KVM).
    #[serde(default)]
    pub kvm_enabled: bool,
    /// Which edge of this screen the KVM neighbour sits on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kvm_edge: Option<KvmEdge>,
}

/// How a trusted device relates to you — decides what auto‑syncs to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relationship {
    /// One of *your own* devices: clipboard + folder sync flow freely to it.
    #[serde(alias = "self")]
    SelfDevice,
    /// Someone else (a colleague): only explicit, targeted sends — never
    /// auto‑share clipboard or folder contents. The safe default.
    #[default]
    Contact,
}

/// A device the user has approved to connect.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustEntry {
    pub id: String,
    pub name: String,
    /// Whether this is your own device or someone else's (gates auto‑sync).
    #[serde(default)]
    pub relationship: Relationship,
}

fn default_poll_ms() -> u64 {
    400
}

fn default_history_limit() -> usize {
    50
}

fn default_download_dir() -> PathBuf {
    directories::UserDirs::new()
        .and_then(|dirs| dirs.download_dir().map(|d| d.join("Ferry")))
        .unwrap_or_else(|| PathBuf::from("ferry-downloads"))
}

impl Default for Config {
    fn default() -> Self {
        let device_name = gethostname::gethostname().to_string_lossy().into_owned();
        Self {
            device_id: DeviceId::new(),
            device_name,
            room: "ferry".to_string(),
            port: 45_321,
            clipboard_poll_ms: default_poll_ms(),
            download_dir: default_download_dir(),
            sync_dir: None,
            trusted: Vec::new(),
            sync_excludes: Vec::new(),
            history_limit: default_history_limit(),
            kvm_enabled: false,
            kvm_edge: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_trust_entry_without_relationship_loads_as_contact() {
        // Configs written before relationships existed must still parse.
        let t: TrustEntry = toml::from_str("id = \"abc\"\nname = \"Box\"\n").unwrap();
        assert_eq!(t.relationship, Relationship::Contact);
    }

    #[test]
    fn relationship_roundtrips() {
        let t = TrustEntry {
            id: "abc".into(),
            name: "Box".into(),
            relationship: Relationship::SelfDevice,
        };
        let back: TrustEntry = toml::from_str(&toml::to_string(&t).unwrap()).unwrap();
        assert_eq!(back.relationship, Relationship::SelfDevice);
    }
}

impl Config {
    /// Path to `config.toml` in the platform's config directory.
    pub fn config_path() -> Result<PathBuf> {
        let dirs = directories::ProjectDirs::from(APP_QUALIFIER, APP_ORG, APP_NAME)
            .ok_or_else(|| Error::Config("cannot determine a config directory".into()))?;
        Ok(dirs.config_dir().join("config.toml"))
    }

    /// Load the config, creating a default one on first run.
    pub fn load_or_create() -> Result<Self> {
        let path = Self::config_path()?;
        if path.exists() {
            let text = std::fs::read_to_string(&path)?;
            toml::from_str(&text).map_err(|e| Error::Config(e.to_string()))
        } else {
            let cfg = Config::default();
            cfg.save()?;
            Ok(cfg)
        }
    }

    /// Persist the config to disk.
    pub fn save(&self) -> Result<()> {
        let path = Self::config_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| Error::Config(e.to_string()))?;
        std::fs::write(&path, text)?;
        Ok(())
    }
}
