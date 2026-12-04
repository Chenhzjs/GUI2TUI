pub mod atspi;
pub mod bootstrap;
mod desktop;
#[cfg(target_os = "macos")]
mod macos_ax;
pub mod protocol_compat;
pub mod static_visual;
pub mod text_evidence;
#[cfg(windows)]
mod windows_uia;

pub use atspi::{
    ApplicationRef, AtspiBackend, BackendError, CollectionProbe, CollectionQueryProbe,
    CurrentSelectionAddress, DEFAULT_EVENT_BUFFER_CAPACITY, DocumentProbe, EventDelivery,
    EventSubscription, InspectOptions, MAX_EXTERNAL_TEXT_BYTES, RelationEnrichmentMetrics,
    SelectionMembershipOutcome, SelectionMutation, SessionEnvironment, TextRangeRead,
    external_text_limit, set_external_text_limit,
};
pub use bootstrap::{BootstrapMetrics, BootstrapResult, BootstrapStrategy, BootstrapUsed};
pub use desktop::DesktopBackend;
pub use protocol_compat::{BulkAccessibleRecord, CacheWireFormat};
