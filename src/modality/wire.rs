//! One operation per private Unix socket connection. Control frames are
//! length-prefixed JSON (64 KiB max). Artifact bytes follow only Approved;
//! the sender half-closes its write side to delimit exactly one payload.
//! No remote executable, directory operation, download, or resume protocol.

use super::{
    ArtifactDescriptor, CancellationToken, LocalModalityCapabilities, ModalityKind,
    ReferencedResource,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    io::{self, Read, Write},
    path::Path,
};

#[cfg(unix)]
mod unix;
#[cfg(all(unix, debug_assertions))]
pub(crate) use unix::debug_paced_artifact;
#[cfg(unix)]
pub use unix::{
    LocalSocket, capabilities, print_metrics, send_artifact_with_progress,
    send_reference_cancellable, serve_connection,
};

const MAX_CONTROL: usize = 64 * 1024;

/// Never render arbitrary endpoint error strings: they may contain URIs or
/// untrusted terminal escapes. Keep established wire shape, allowlist messages.
pub fn user_failure_message(reason: &str) -> &'static str {
    match reason {
        "Local authorization denied" => {
            "Permission denied by local viewer. GUI unchanged; approval is required."
        }
        "Resource permission denied" => {
            "Permission denied while accessing the resource. Check local file permissions."
        }
        "Resource type or scheme unsupported" => {
            "Resource type or scheme is unsupported by this local viewer (read-only)."
        }
        "Local handler unavailable" => {
            "Local viewer handler unavailable. Configure a matching handler and reconnect."
        }
        "Resource access blocked by safety policy" => {
            "Resource access blocked by safety policy. No resource opened."
        }
        "Referenced resource disappeared" => {
            "Referenced resource is no longer available. Resolve it again explicitly."
        }
        "Artifact size limit exceeded" => {
            "Artifact exceeds the configured size limit; no payload requested."
        }
        _ => "Local handoff failed. Check the local viewer; no successful Open was confirmed.",
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "request", deny_unknown_fields)]
pub enum Request {
    Capabilities {},
    Reference {
        kind: ModalityKind,
        resource: ReferencedResource,
    },
    Artifact {
        descriptor: ArtifactDescriptor,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "status", deny_unknown_fields)]
pub enum Response {
    Capabilities {
        capabilities: LocalModalityCapabilities,
    },
    Approved,
    Opened {
        reference_only: bool,
        artifact_bytes: u64,
    },
    Failed {
        reason: String,
        artifact_bytes: u64,
    },
}

pub fn write_control<T: Serialize>(stream: &mut impl Write, value: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() > MAX_CONTROL {
        return Err(io::Error::other("control frame too large"));
    }
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()
}

pub fn read_control<T: DeserializeOwned>(stream: &mut impl Read) -> io::Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_CONTROL {
        return Err(io::Error::other("control frame too large"));
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    // Never include serde's value-containing error in a remote/log diagnostic.
    serde_json::from_slice(&bytes).map_err(|_| io::Error::other("invalid control descriptor"))
}

pub fn send_reference(
    socket: &Path,
    kind: ModalityKind,
    resource: ReferencedResource,
) -> io::Result<Response> {
    send_reference_cancellable(socket, kind, resource, &CancellationToken::default())
}

pub fn send_artifact(
    socket: &Path,
    descriptor: ArtifactDescriptor,
    payload: &mut impl Read,
    cancel: &CancellationToken,
) -> io::Result<(Response, u64)> {
    send_artifact_with_progress(socket, descriptor, payload, cancel, |_, _| {})
}

#[cfg(windows)]
fn unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "The local modality companion uses a Unix socket",
    )
}

#[cfg(windows)]
pub fn capabilities(_: &Path) -> io::Result<LocalModalityCapabilities> {
    Err(unavailable())
}

#[cfg(windows)]
pub fn send_reference_cancellable(
    _: &Path,
    _: ModalityKind,
    _: ReferencedResource,
    _: &CancellationToken,
) -> io::Result<Response> {
    Err(unavailable())
}

#[cfg(windows)]
pub fn send_artifact_with_progress(
    _: &Path,
    _: ArtifactDescriptor,
    _: &mut impl Read,
    _: &CancellationToken,
    _: impl FnMut(u64, u64),
) -> io::Result<(Response, u64)> {
    Err(unavailable())
}

#[cfg(all(windows, debug_assertions))]
pub(crate) fn debug_paced_artifact(
    _: &Path,
    _: &Path,
    _: ArtifactDescriptor,
    _: &Path,
    _: &CancellationToken,
) -> io::Result<(Response, u64)> {
    Err(unavailable())
}
