//! The `[evidence.proxmox]` table: where the Proxmox API is and how long to
//! wait for it.
//!
//! Rationale: the token is a secret, so it is not here. It comes only from
//! `BEACON_PROXMOX_TOKEN` (see `ProxmoxToken`), which keeps it out of
//! `beacon.toml`, git and every settings save. What is left is safe to
//! write down. The timeout sits under the diagnosis host's 5 s deadline, so
//! a slow Proxmox yields this source's own "did not answer" reason rather
//! than the host's blanket timeout.

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use url::Url;

/// How long one answer's reads may take together by default: under the
/// diagnosis host's 5 s deadline, so the source's own reason reaches the
/// evidence lines.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(4);

fn default_timeout() -> Duration {
    DEFAULT_TIMEOUT
}

/// Where Proxmox is. Holds no secret.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxmoxConfig {
    /// The API's base, as in `https://pve1.example.com:8006`.
    pub url: Url,
    /// A PEM file holding the CA that signed Proxmox's certificate. When set,
    /// it is the only CA trusted. There is no "insecure" option.
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
    /// How long one answer's reads may take together (a stopped guest's
    /// facts read its status and then its task list).
    #[serde(default = "default_timeout", with = "humantime_serde")]
    pub timeout: Duration,
}
