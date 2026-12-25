//! Driver files: the install layout on disk, versions, rollback, downloads of the driver
//! files published with a sqlr release on GitHub, and manual installs from a local file.
//! The signed-index code remains for tests and local mirrors; the app reads no index.
//!
//! Layout: `<data dir>/drivers/<id>/<version>/{driver.toml, manifest.json, <executable>, …}`
//! and `<data dir>/drivers/<id>/active`, which names the version in use. Nothing is fetched
//! until a caller asks.

#![cfg_attr(not(test), deny(clippy::unwrap_used))]

mod download;
mod index;
mod install;
mod manual;
mod release;
mod verify;

pub use download::Fetcher;
pub use index::{Artifact, MavenArtifact, RegistryEntry, is_newer, platform_key};
pub use install::{InstalledDriver, MAVEN_CENTRAL, Registry};
pub use manual::ManualInspection;
pub use release::{GITHUB_RELEASES, ReleaseSource};
pub use verify::{sha256_hex, verify_signature};

use sqlr_core::DriverError;

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("cannot fetch {url}: {reason}")]
    Fetch { url: String, reason: String },
    /// No answer came: the network, the proxy or the server is at fault, not the file.
    #[error("{0}")]
    Unreachable(String),
    #[error("{url} does not exist")]
    NotFound { url: String },
    #[error("the registry index is invalid: {0}")]
    BadIndex(String),
    #[error("signature check failed for {what}: {reason}")]
    Signature { what: String, reason: String },
    #[error("sha256 mismatch for {what}: expected {expected}, got {got}")]
    Sha256Mismatch {
        what: String,
        expected: String,
        got: String,
    },
    #[error("{url} redirects to another host ({to}); refused")]
    RedirectToOtherHost { url: String, to: String },
    #[error("the sqlr {version} release has no driver files: {reason}")]
    ReleaseUnavailable { version: String, reason: String },
    #[error("{id} has no build for {platform}")]
    NoBuildForPlatform { id: String, platform: String },
    #[error("not a usable driver archive: {0}")]
    UnsafeArchive(String),
    #[error("{0} is damaged or incomplete: download it again")]
    DamagedArchive(String),
    #[error("{0} is not a driver file: drivers come as .tar.gz archives")]
    NotAnArchive(String),
    #[error("the driver does not start: {0}")]
    Probe(DriverError),
    #[error("{id} {version} is already installed")]
    AlreadyInstalled { id: String, version: String },
    #[error("{0} is not installed")]
    NotInstalled(String),
    #[error("{0}")]
    Io(String),
}

impl From<std::io::Error> for RegistryError {
    fn from(e: std::io::Error) -> Self {
        RegistryError::Io(e.to_string())
    }
}

/// The project's registry key (minisign). Registry indexes and artifacts must verify
/// against it. PLACEHOLDER: no registry is published yet, and the secret half of this key
/// was discarded; the maintainers replace it with their own public key (see
/// `tools/sign-index`) when they publish the first index.
pub const REGISTRY_PUBLIC_KEY: &str = "RWQRI4ohhT8/D7wkEhQknI8svAH6C/cOvTroHgMLG++lY2UgfZm8bFnX";

/// What went wrong with an HTTP request, for the person who waits for it: the host and the
/// first cause, not the address of the request.
pub fn network_reason(error: &reqwest::Error) -> String {
    let host = error
        .url()
        .and_then(|url| url.host_str())
        .unwrap_or("the server");
    if error.is_timeout() {
        return format!("{host} did not answer in time");
    }
    if let Some(status) = error.status() {
        return format!("{host} answered {status}");
    }
    let mut cause: &dyn std::error::Error = error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    if error.is_connect() {
        format!("cannot reach {host} ({cause}): check the network connection and the proxy")
    } else {
        format!("the connection to {host} was interrupted ({cause})")
    }
}
