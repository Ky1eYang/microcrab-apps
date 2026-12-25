//! Runtime-independent host broker traits for sandboxed L2/L3 execution.
//!
//! This module intentionally contains zero Bashkit types so future isolated
//! runtimes (for example L3 Python) can reuse the exact same broker contract.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Closed error vocabulary returned by workspace and network brokers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", content = "message", rename_all = "snake_case")]
pub enum BrokerError {
    NotFound(String),
    PermissionDenied(String),
    AlreadyExists(String),
    IsADirectory(String),
    NotADirectory(String),
    DirectoryNotEmpty(String),
    ParentNotFound(String),
    TooLarge(String),
    InvalidPath(String),
    Unsupported(String),
    Cancelled(String),
    Timeout(String),
    Unavailable(String),
    Io(String),
}

impl BrokerError {
    /// Wire-level error code string shared with Kotlin brokers.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound(_) => "not_found",
            Self::PermissionDenied(_) => "permission_denied",
            Self::AlreadyExists(_) => "already_exists",
            Self::IsADirectory(_) => "is_a_directory",
            Self::NotADirectory(_) => "not_a_directory",
            Self::DirectoryNotEmpty(_) => "directory_not_empty",
            Self::ParentNotFound(_) => "parent_not_found",
            Self::TooLarge(_) => "too_large",
            Self::InvalidPath(_) => "invalid_path",
            Self::Unsupported(_) => "unsupported",
            Self::Cancelled(_) => "cancelled",
            Self::Timeout(_) => "timeout",
            Self::Unavailable(_) => "unavailable",
            Self::Io(_) => "io",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::NotFound(m)
            | Self::PermissionDenied(m)
            | Self::AlreadyExists(m)
            | Self::IsADirectory(m)
            | Self::NotADirectory(m)
            | Self::DirectoryNotEmpty(m)
            | Self::ParentNotFound(m)
            | Self::TooLarge(m)
            | Self::InvalidPath(m)
            | Self::Unsupported(m)
            | Self::Cancelled(m)
            | Self::Timeout(m)
            | Self::Unavailable(m)
            | Self::Io(m) => m,
        }
    }

    pub fn from_code(code: &str, message: String) -> Self {
        match code {
            "not_found" => Self::NotFound(message),
            "permission_denied" | "denied" => Self::PermissionDenied(message),
            "already_exists" => Self::AlreadyExists(message),
            "is_a_directory" => Self::IsADirectory(message),
            "not_a_directory" => Self::NotADirectory(message),
            "directory_not_empty" => Self::DirectoryNotEmpty(message),
            "parent_not_found" => Self::ParentNotFound(message),
            "too_large" | "limit" => Self::TooLarge(message),
            "invalid_path" | "invalid_request" => Self::InvalidPath(message),
            "unsupported" => Self::Unsupported(message),
            "cancelled" => Self::Cancelled(message),
            "timeout" => Self::Timeout(message),
            "unavailable" => Self::Unavailable(message),
            _ => Self::Io(message),
        }
    }
}

impl fmt::Display for BrokerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}

impl std::error::Error for BrokerError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Directory,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryStat {
    pub kind: EntryKind,
    pub size: u64,
    #[serde(default)]
    pub modified_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirItem {
    pub name: String,
    pub stat: EntryStat,
}

/// Runtime-independent filesystem broker implemented by the trusted Host process.
#[async_trait]
pub trait WorkspaceBroker: Send + Sync {
    async fn stat(&self, path: &str) -> Result<EntryStat, BrokerError>;
    async fn exists(&self, path: &str) -> Result<bool, BrokerError>;
    async fn read_dir(&self, path: &str, max_entries: usize) -> Result<Vec<DirItem>, BrokerError>;
    /// Read at most `max_bytes` starting at `offset`.
    /// Brokers must fail with `BrokerError::TooLarge` rather than materializing
    /// an unbounded payload when a caller asks for more than the host cap.
    async fn read_range(
        &self,
        path: &str,
        offset: u64,
        max_bytes: usize,
    ) -> Result<Vec<u8>, BrokerError>;
    /// Atomically replace or create `path` with bounded bytes.
    async fn write_file(&self, path: &str, data: &[u8]) -> Result<(), BrokerError>;
    /// Append bounded bytes to `path`, creating it if necessary.
    async fn append_file(&self, path: &str, data: &[u8]) -> Result<(), BrokerError>;
    async fn mkdir(&self, path: &str, recursive: bool) -> Result<(), BrokerError>;
    async fn remove(&self, path: &str, recursive: bool) -> Result<(), BrokerError>;
    async fn rename(&self, from: &str, to: &str) -> Result<(), BrokerError>;
}

/// Outbound single-hop HTTP request forwarded to the trusted Host network broker.
///
/// Intentionally omits `Debug` so request headers (which may carry explicit
/// authorization material) are never logged accidentally.
#[derive(Clone, Serialize, Deserialize)]
pub struct NetworkHopRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    #[serde(skip)]
    pub body: Option<Vec<u8>>,
    pub timeout_ms: u64,
    #[serde(default)]
    pub connect_timeout_ms: Option<u64>,
    pub max_response_bytes: usize,
}

/// Response from a single brokered HTTP hop.
#[derive(Clone, Serialize, Deserialize)]
pub struct NetworkHopResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    #[serde(skip)]
    pub body: Vec<u8>,
}

/// Runtime-independent per-hop HTTP broker implemented by the trusted Host.
#[async_trait]
pub trait NetworkBroker: Send + Sync {
    async fn execute_hop(
        &self,
        request: NetworkHopRequest,
    ) -> Result<NetworkHopResponse, BrokerError>;
}

/// Strictly normalize a virtual sandbox path rooted at `/`.
///
/// Rejects NUL bytes, backslashes, and any `..` traversal component so callers
/// cannot bypass broker containment even when paired with symlink checks on the
/// Host side.
pub fn normalize_virtual_path(raw: &str) -> Result<String, BrokerError> {
    if raw.is_empty() {
        return Err(BrokerError::InvalidPath("empty path".into()));
    }
    if raw.contains('\0') {
        return Err(BrokerError::InvalidPath("path contains NUL byte".into()));
    }
    if raw.contains('\\') {
        return Err(BrokerError::InvalidPath(
            "backslash path separators are not permitted".into(),
        ));
    }

    let mut parts: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => continue,
            ".." => {
                return Err(BrokerError::PermissionDenied(
                    "parent directory traversal is not permitted".into(),
                ));
            }
            other => parts.push(other),
        }
    }

    if parts.is_empty() {
        Ok("/".into())
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

/// Returns true if the header name is an ambient credential header stripped by
/// default unless explicitly allowed by the host broker.
pub fn is_credential_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "cookie" | "cookie2" | "authorization" | "proxy-authorization"
    )
}
