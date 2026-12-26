//! The two reads this source makes of the Proxmox API: a guest's task list
//! and its current status. Nothing here writes.
//!
//! Rationale: every way a read can fail becomes a `SourceError` that names
//! the cause for a person (a refused token, a status, a body that is not
//! the JSON expected, an unreachable or untrusted host), so the diagnosis
//! records missing evidence with a reason and the cause stays `unknown`.
//! The token travels only in a header marked sensitive, and no error is
//! built from a header, so it cannot reach an error text. Redirects are not
//! followed: a 3xx is reported as the answer it is, and the header never
//! goes anywhere but the configured host.

use std::error::Error as _;
use std::time::Instant;

use beacon_core::diagnosis::GuestKind;
use beacon_core::evidence::SourceError;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use reqwest::{redirect, Certificate, Client, StatusCode};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use url::Url;

use crate::{ProxmoxConfig, ProxmoxToken};

/// How many tasks one read asks for: enough to reach back to a guest's
/// last start through months of backups and console sessions.
const TASK_LIMIT: &str = "500";

/// One row of `GET /nodes/{node}/tasks`. `status` and `endtime` are absent
/// while a task is still running. Unknown fields are ignored: Proxmox adds
/// them between versions.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct TaskRow {
    pub upid: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// The guest id the task was about, as a string ("105").
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    /// "OK", or the error or warning text it ended with.
    #[serde(default)]
    pub status: Option<String>,
    /// Unix seconds.
    #[serde(default)]
    pub endtime: Option<i64>,
}

/// The parts of `GET /nodes/{node}/{lxc|qemu}/{vmid}/status/current` this
/// source reads.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GuestStatus {
    /// "running" or "stopped".
    pub status: String,
    /// Seconds since the guest's current boot; 0 when stopped.
    #[serde(default)]
    pub uptime: Option<u64>,
    /// CPU usage as a fraction of one core (0.0..1.0).
    #[serde(default)]
    pub cpu: Option<f64>,
    /// Memory in use, in bytes.
    #[serde(default)]
    pub mem: Option<u64>,
    /// Total memory, in bytes.
    #[serde(default)]
    pub maxmem: Option<u64>,
    /// Disk in use, in bytes.
    #[serde(default)]
    pub disk: Option<u64>,
    /// Total disk size, in bytes.
    #[serde(default)]
    pub maxdisk: Option<u64>,
    /// Balloon target in bytes; absent or zero when ballooning is disabled.
    #[serde(default)]
    pub balloon: Option<u64>,
    /// Guest-reported free memory in bytes, when available.
    #[serde(default)]
    pub freemem: Option<u64>,
}

/// Memory figures from `GET /nodes/{node}/status`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct NodeMem {
    pub used: u64,
    pub total: u64,
}

/// Root filesystem figures from `GET /nodes/{node}/status`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct NodeRootfs {
    pub used: u64,
    pub total: u64,
}

/// The parts of `GET /nodes/{node}/status` this source reads.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct NodeStatus {
    #[serde(default)]
    pub cpu: Option<f64>,
    #[serde(default)]
    pub memory: Option<NodeMem>,
    #[serde(default)]
    pub rootfs: Option<NodeRootfs>,
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

/// A client bound to one Proxmox and one token.
pub(crate) struct Api {
    client: Client,
    base: Url,
    auth: HeaderValue,
    timeout: std::time::Duration,
    /// What a TLS failure's evidence line tells the operator to check.
    tls_hint: &'static str,
}

impl Api {
    pub fn new(config: &ProxmoxConfig, token: &ProxmoxToken) -> Result<Self, String> {
        if config.url.cannot_be_a_base() {
            return Err(format!(
                "the Proxmox url {} cannot have API paths under it",
                config.url
            ));
        }
        let mut auth = HeaderValue::from_str(&format!("PVEAPIToken={}", token.secret()))
            .map_err(|_| "the Proxmox token holds characters a header cannot carry".to_string())?;
        auth.set_sensitive(true);

        let mut builder = Client::builder()
            .timeout(config.timeout)
            .redirect(redirect::Policy::none());
        if let Some(path) = &config.ca_file {
            let pem =
                std::fs::read(path).map_err(|e| format!("ca_file {}: {e}", path.display()))?;
            let certs = Certificate::from_pem_bundle(&pem)
                .map_err(|e| format!("ca_file {} is not PEM: {e}", path.display()))?;
            if certs.is_empty() {
                return Err(format!("ca_file {} holds no certificate", path.display()));
            }
            builder = builder.tls_certs_only(certs);
        }
        let client = builder
            .build()
            .map_err(|e| format!("could not build the Proxmox client: {}", chain(&e)))?;
        Ok(Self {
            client,
            base: config.url.clone(),
            auth,
            timeout: config.timeout,
            tls_hint: if config.ca_file.is_some() {
                "check that ca_file holds the CA that signed proxmox's certificate"
            } else {
                "set ca_file to the CA that signed proxmox's certificate"
            },
        })
    }

    /// When reads that start now must be done: one timeout from now. The
    /// reads of one answer share it, so the source answers, or gives its
    /// own reason, within one timeout, under the diagnosis host's deadline.
    pub fn deadline(&self) -> Instant {
        Instant::now() + self.timeout
    }

    /// The guest's task list, newest first as Proxmox gives it.
    pub async fn tasks(
        &self,
        node: &str,
        vmid: u32,
        what: &str,
        deadline: Instant,
    ) -> Result<Vec<TaskRow>, SourceError> {
        let mut url = self.url(&["nodes", node, "tasks"])?;
        url.query_pairs_mut()
            .append_pair("vmid", &vmid.to_string())
            .append_pair("limit", TASK_LIMIT)
            .append_pair("source", "all");
        self.get(url, what, deadline).await
    }

    /// The guest's current status.
    pub async fn status(
        &self,
        node: &str,
        kind: GuestKind,
        vmid: u32,
        what: &str,
        deadline: Instant,
    ) -> Result<GuestStatus, SourceError> {
        let kind = match kind {
            GuestKind::Ct => "lxc",
            GuestKind::Vm => "qemu",
        };
        let vmid = vmid.to_string();
        let url = self.url(&["nodes", node, kind, &vmid, "status", "current"])?;
        self.get(url, what, deadline).await
    }

    /// The node's current status.
    pub async fn node_status(
        &self,
        node: &str,
        what: &str,
        deadline: Instant,
    ) -> Result<NodeStatus, SourceError> {
        let url = self.url(&["nodes", node, "status"])?;
        self.get(url, what, deadline).await
    }

    /// `{base}/api2/json/<segments>`, each segment percent-encoded.
    fn url(&self, segments: &[&str]) -> Result<Url, SourceError> {
        let mut url = self.base.clone();
        url.set_query(None);
        url.path_segments_mut()
            .map_err(|()| SourceError(format!("the Proxmox url {} has no path", self.base)))?
            .pop_if_empty()
            .extend(["api2", "json"])
            .extend(segments);
        Ok(url)
    }

    /// One GET, done by `deadline` (the request's timeout is what is left
    /// of it).
    async fn get<T: DeserializeOwned>(
        &self,
        url: Url,
        what: &str,
        deadline: Instant,
    ) -> Result<T, SourceError> {
        let timed_out = || {
            SourceError(format!(
                "proxmox did not answer within {:?} reading {what}",
                self.timeout
            ))
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(timed_out());
        }
        tracing::debug!(what, "reading proxmox");
        let response = self
            .client
            .get(url)
            .timeout(left)
            .header(AUTHORIZATION, self.auth.clone())
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    return timed_out();
                }
                SourceError(if e.is_connect() && is_tls(&e) {
                    format!(
                        "TLS handshake with proxmox at {} failed reading {what} ({}): {}",
                        self.base,
                        self.tls_hint,
                        chain(&e)
                    )
                } else if e.is_connect() {
                    format!(
                        "could not connect to proxmox at {} reading {what}: {}",
                        self.base,
                        chain(&e)
                    )
                } else {
                    format!("proxmox request failed reading {what}: {}", chain(&e))
                })
            })?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(SourceError(format!(
                "proxmox refused the API token ({status}) reading {what}; \
                 check that the token exists and holds PVEAuditor"
            )));
        }
        if !status.is_success() {
            return Err(SourceError(format!(
                "proxmox answered {status} reading {what}"
            )));
        }
        let body = response.bytes().await.map_err(|e| {
            if e.is_timeout() {
                return timed_out();
            }
            SourceError(format!(
                "proxmox's answer was cut off reading {what}: {}",
                chain(&e)
            ))
        })?;
        serde_json::from_slice::<Envelope<T>>(&body)
            .map(|envelope| envelope.data)
            .map_err(|e| {
                SourceError(format!(
                    "proxmox's answer reading {what} is not the JSON expected: {e}"
                ))
            })
    }
}

/// Whether a connect error is a failed TLS handshake: an untrusted or
/// invalid certificate, or a peer that does not speak TLS. rustls reports
/// every handshake failure as an `io::Error` of kind `InvalidData`, which
/// the connector wraps in another `io::Error` (kind `Other`). An
/// `io::Error`'s `source()` skips its own payload, so each one is opened
/// with `get_ref`. A refused or unreachable host is another kind.
fn is_tls(e: &reqwest::Error) -> bool {
    let mut source = e.source();
    while let Some(cause) = source {
        let mut io = cause.downcast_ref::<std::io::Error>();
        while let Some(inner) = io {
            if inner.kind() == std::io::ErrorKind::InvalidData {
                return true;
            }
            io = inner
                .get_ref()
                .and_then(|payload| payload.downcast_ref::<std::io::Error>());
        }
        source = cause.source();
    }
    false
}

/// An error and its sources, joined, so "connection refused" or a TLS
/// reason reaches the evidence line rather than only "error sending
/// request".
fn chain(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}
