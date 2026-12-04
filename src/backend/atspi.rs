use std::{
    collections::{HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use atspi::{
    AccessibilityConnection, CoordType, Granularity, Interface, InterfaceSet, MatchType,
    ObjectMatchRule, ObjectRef, ObjectRefOwned, Role, SortOrder, State, StateSet,
    TreeTraversalType,
    events::{CacheEvents, Event, ObjectEvents, WindowEvents},
    proxy::{
        accessible::ObjectRefExt, action::ActionProxy, collection::CollectionProxy,
        component::ComponentProxy, document::DocumentProxy, hyperlink::HyperlinkProxy,
        hypertext::HypertextProxy, proxy_ext::ProxyExt, table::TableProxy,
        table_cell::TableCellProxy, text::TextProxy, value::ValueProxy,
    },
};
use futures_lite::StreamExt;
use thiserror::Error;
use tracing::warn;
use zbus::{MessageStream, message::Type as MessageType, names::UniqueName, zvariant::ObjectPath};

use super::text_evidence::{TextChangeProof, TextReadbackEvidence};
use crate::{
    backend::{
        bootstrap::{
            BootstrapMetrics, BootstrapResult, BootstrapStrategy, BootstrapUsed, reconstruct_tree,
        },
        protocol_compat::{
            BulkAccessibleRecord, CacheFetch, fetch_cache, normalize_legacy_property_event,
        },
    },
    semantic::{
        BackendLocator, BackendRelation, DebugInfo, Geometry, RelationState, RuntimeIdAllocator,
        RuntimeNodeId, SemanticAction, SemanticCache, SemanticCapability, SemanticNode,
        SemanticRelationKind, SemanticRole, SemanticState, TextInputKind, TreeTruncation,
    },
};

#[derive(Clone, Debug)]
pub struct ApplicationRef {
    pub index: usize,
    pub name: String,
    pub backend_locator: BackendLocator,
}

#[cfg(target_os = "macos")]
impl ApplicationRef {
    pub(crate) fn from_macos_ax(
        index: usize,
        name: String,
        backend_locator: BackendLocator,
    ) -> Self {
        Self {
            index,
            name,
            backend_locator,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct InspectOptions {
    pub verbose: bool,
    pub max_depth: usize,
    pub max_nodes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ValueMutation {
    pub previous: f64,
    pub requested: f64,
    pub resulting: f64,
    pub normalized: bool,
}

/// A state-setting request can be satisfied by fresh public readback alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionMembershipOutcome {
    AlreadySatisfied,
    AcceptedAndConfirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurrentSelectionAddress {
    DirectChild(usize),
    TableRow(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionMutation {
    pub address: CurrentSelectionAddress,
    pub already_selected: bool,
}

pub const MAX_EXTERNAL_TEXT_BYTES: usize = 256 * 1024;
static EXTERNAL_TEXT_LIMIT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(MAX_EXTERNAL_TEXT_BYTES);
pub fn external_text_limit() -> usize {
    EXTERNAL_TEXT_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}
pub fn set_external_text_limit(bytes: usize) {
    EXTERNAL_TEXT_LIMIT.store(
        bytes.clamp(1, i32::MAX as usize),
        std::sync::atomic::Ordering::Relaxed,
    );
}
const TEXT_WRITE_VERIFICATION_TIMEOUT: Duration = Duration::from_millis(750);
const TEXT_WRITE_VERIFICATION_POLL: Duration = Duration::from_millis(25);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComplexTextMutation {
    pub requested: String,
    pub resulting: String,
}

#[derive(Clone, Copy, Debug)]
struct ValueMetadata {
    current: f64,
    minimum: f64,
    maximum: f64,
    increment: f64,
}

impl ValueMetadata {
    fn is_usable(self) -> bool {
        [self.current, self.minimum, self.maximum, self.increment]
            .iter()
            .all(|value| value.is_finite())
            && self.minimum <= self.maximum
            && self.increment > 0.0
            && self.current >= self.minimum
            && self.current <= self.maximum
    }
}

#[derive(Clone, Debug, Default)]
pub struct SessionEnvironment {
    pub xdg_session_type: Option<String>,
    pub dbus_session_bus_address: Option<String>,
    pub display: Option<String>,
    pub wayland_display: Option<String>,
}

impl SessionEnvironment {
    pub fn detect() -> Self {
        Self {
            xdg_session_type: std::env::var("XDG_SESSION_TYPE").ok(),
            dbus_session_bus_address: std::env::var("DBUS_SESSION_BUS_ADDRESS").ok(),
            display: std::env::var("DISPLAY").ok(),
            wayland_display: std::env::var("WAYLAND_DISPLAY").ok(),
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "XDG_SESSION_TYPE={}, DBUS_SESSION_BUS_ADDRESS={}, DISPLAY={}, WAYLAND_DISPLAY={}",
            session_type(&self.xdg_session_type),
            presence(&self.dbus_session_bus_address),
            presence(&self.display),
            presence(&self.wayland_display)
        )
    }
}

fn presence(value: &Option<String>) -> &'static str {
    if value.is_some() { "<set>" } else { "<unset>" }
}

fn session_type(value: &Option<String>) -> &str {
    match value.as_deref() {
        Some("x11") => "x11",
        Some("wayland") => "wayland",
        Some(_) => "<other>",
        None => "<unset>",
    }
}

#[derive(Debug, Error)]
pub enum BackendError {
    #[cfg(any(target_os = "macos", windows))]
    #[error("{0}")]
    NativeAccessibility(String),
    #[error("{0} is unavailable through the selected Accessibility backend")]
    UnsupportedDesktopOperation(&'static str),
    #[error("No accessible AT-SPI desktop session found. {environment}.")]
    NoDesktopSession {
        environment: String,
        source: Box<zbus::Error>,
    },
    #[error(
        "No accessible AT-SPI desktop session found. The session D-Bus is reachable, but the AT-SPI bus is unavailable. {environment}."
    )]
    AtspiUnavailable {
        environment: String,
        source: atspi::AtspiError,
    },
    #[error("failed to enumerate applications from the AT-SPI registry: {0}")]
    EnumerateApplications(atspi::AtspiError),
    #[error("failed to register or consume AT-SPI events: {0}")]
    EventStream(atspi::AtspiError),
    #[error("semantic cache error: {0}")]
    SemanticCache(String),
    #[error("AT-SPI cache bootstrap failed: {0}")]
    CacheBootstrap(String),
    #[error("no accessible applications are currently exposed by AT-SPI")]
    NoApplications,
    #[error("application index {0} does not exist; run with --list to see current indices")]
    ApplicationIndexNotFound(usize),
    #[error("application '{0}' was not found; run with --list to see accessible applications")]
    ApplicationNotFound(String),
    #[error("application selector '{selector}' is ambiguous; matches: {matches}")]
    AmbiguousApplication { selector: String, matches: String },
    #[error("invalid NODE_ID: {0}")]
    InvalidNodeId(#[from] crate::semantic::BackendLocatorError),
    #[error("AT-SPI object {0} is unavailable or has become stale: {1}")]
    ObjectUnavailable(String, atspi::AtspiError),
    #[error("AT-SPI object {0} does not expose the Action interface")]
    ActionUnsupported(String),
    #[error("AT-SPI focus request was rejected for object {0}")]
    FocusRejected(String),
    #[error("AT-SPI object {0} exposes the Action interface but has no available actions")]
    NoActions(String),
    #[error("AT-SPI container {0} does not expose the Selection interface")]
    SelectionUnsupported(String),
    #[error("selection child index {index} is too large for AT-SPI container {node_id}")]
    SelectionIndexOutOfRange { node_id: String, index: usize },
    #[error("selection of child {index} was rejected by AT-SPI container {node_id}")]
    SelectionRejected { node_id: String, index: usize },
    #[error("the exact selection target {target_id} is not a current member of {container_id}")]
    SelectionTargetNotCurrent {
        container_id: String,
        target_id: String,
    },
    #[error("the current selection target {0} is unavailable")]
    SelectionTargetUnavailable(String),
    #[error("single-item Select is unavailable for multiselectable collection {0}")]
    MultiSelectionUnsupported(String),
    #[error("selection readback for {0} did not identify one exact current target")]
    SelectionReadbackAmbiguous(String),
    #[error("page switching is unavailable for the current PageTabList {0}")]
    PageSwitchUnsupported(String),
    #[error("current-page readback for {0} did not identify one exact PageTab")]
    PageSwitchReadbackAmbiguous(String),
    #[error("AT-SPI Table row selection is unavailable for {0}")]
    TableRowSelectionUnsupported(String),
    #[error("the exact current Table cell {target_id} cannot be mapped safely in {table_id}")]
    TableRowTargetNotCurrent { table_id: String, target_id: String },
    #[error("AT-SPI object {0} is not a supported editable plain-text input")]
    TextEditUnsupported(String),
    #[error("password editing is disabled by GUI2TUI for AT-SPI object {0}")]
    PasswordEditDisabled(String),
    #[error("password/secret content reading is disabled by GUI2TUI for AT-SPI object {0}")]
    SecretContentDisabled(String),
    #[error("AT-SPI object {0} does not expose readable Text content")]
    ContentTextUnsupported(String),
    #[error("AT-SPI text range did not advance for {node_id}: {start}..{end}")]
    NonAdvancingTextRange {
        node_id: String,
        start: i32,
        end: i32,
    },
    #[error("application rejected text update for AT-SPI object {0}")]
    TextUpdateRejected(String),
    #[error(
        "application accepted text update for AT-SPI object {0}, but authoritative readback did not match"
    )]
    TextUpdateNotVerified(String),
    #[error("AT-SPI object {0} is not a complete writable multiline text target")]
    ComplexTextUnsupported(String),
    #[error("AT-SPI text target {0} is incomplete or exceeds --max-edit-bytes")]
    ComplexTextIncomplete(String),
    #[error("AT-SPI text target {0} changed while external editing was active")]
    ComplexTextConflict(String),
    #[error("AT-SPI object {0} is not a supported writable Value control")]
    ValueUnsupported(String),
    #[error("AT-SPI Value metadata is unavailable or invalid for {0}")]
    ValueUnavailable(String),
    #[error("Value changed before submission for {0}; reload the parameter")]
    ValueConflict(String),
    #[error(
        "no safe convenience action was found on {node_id}\nAvailable actions:\n{available}\nUse --action-name or --action --index for explicit low-level invocation"
    )]
    NoCompatibleAction { node_id: String, available: String },
    #[error("action index {index} does not exist on {node_id}; available actions: {count}")]
    ActionNotFound {
        node_id: String,
        index: i32,
        count: usize,
    },
    #[error("action {name:?} was not found on {node_id}\nAvailable actions:\n{available}")]
    ActionNameNotFound {
        node_id: String,
        name: String,
        available: String,
    },
    #[error("action name {name:?} is ambiguous on {node_id}; matching indices: {indices}")]
    AmbiguousActionName {
        node_id: String,
        name: String,
        indices: String,
    },
    #[error("AT-SPI action {index} on {node_id} returned false")]
    ActionRejected { node_id: String, index: i32 },
    #[error("D-Bus call failed while accessing {node_id}: {source}")]
    DbusCall {
        node_id: String,
        source: atspi::AtspiError,
    },
    #[error("permission denied while accessing AT-SPI object {node_id}: {source}")]
    PermissionDenied {
        node_id: String,
        source: atspi::AtspiError,
    },
    #[error("--action requires a zero-based --index")]
    MissingActionIndex,
    #[error("--action-name requires NODE_ID and NAME")]
    MissingActionNameArguments,
    #[error("--select-child requires a zero-based --child-index")]
    MissingSelectionChildIndex,
    #[error("AT-SPI operation {operation:?} timed out for {node_id} after {timeout_ms} ms")]
    OperationTimeout {
        operation: &'static str,
        node_id: String,
        timeout_ms: u128,
    },
}

#[derive(Clone)]
pub struct AtspiBackend {
    tree_read_concurrency: usize,
    connection: AccessibilityConnection,
    operation_timeout: Duration,
    application_peers: Arc<std::sync::Mutex<HashMap<String, zbus::Connection>>>,
    application_peer_addresses: Arc<std::sync::Mutex<HashMap<String, String>>>,
}

/// A private, operation-scoped subscriber for one previously validated Text
/// target. Dropping it closes its separate public connection and event stream.
pub struct TextReadbackObservation {
    locator: BackendLocator,
    proof: Arc<std::sync::Mutex<TextChangeProof>>,
    producer: tokio::task::JoinHandle<()>,
}

impl TextReadbackObservation {
    pub fn revision(&self) -> u64 {
        self.proof.lock().expect("text evidence").revision
    }

    pub fn verify(
        &self,
        locator: &BackendLocator,
        revision: u64,
        raw: &str,
    ) -> Option<TextReadbackEvidence> {
        if locator != &self.locator {
            return None;
        }
        self.proof
            .lock()
            .expect("text evidence")
            .verify(revision, raw)
    }
}

impl Drop for TextReadbackObservation {
    fn drop(&mut self) {
        self.producer.abort();
    }
}

pub const DEFAULT_EVENT_BUFFER_CAPACITY: usize = 2048;

#[derive(Clone, Debug)]
pub enum EventDelivery {
    Event(crate::events::NormalizedEvent),
    ResyncRequired { dropped: u64 },
}

pub struct EventSubscription {
    statistics: Arc<EventQueueStatistics>,
    receiver: tokio::sync::mpsc::Receiver<crate::events::NormalizedEvent>,
    resync_required: Arc<AtomicBool>,
    dropped: Arc<AtomicU64>,
    notify: Arc<tokio::sync::Notify>,
    producer: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Default)]
struct EventQueueStatistics {
    received: AtomicU64,
    dequeued: AtomicU64,
    dropped: AtomicU64,
    high_water: AtomicU64,
    resync_requests: AtomicU64,
}
impl EventQueueStatistics {
    fn receive(&self, sender: &tokio::sync::mpsc::Sender<crate::events::NormalizedEvent>) {
        self.received.fetch_add(1, Ordering::Relaxed);
        if sender.capacity() == 0 {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        self.high_water.fetch_max(
            (sender.max_capacity() - sender.capacity() + 1).min(sender.max_capacity()) as u64,
            Ordering::Relaxed,
        );
    }
}

#[derive(Clone, Debug)]
pub struct CollectionQueryProbe {
    pub query: &'static str,
    pub count: Option<usize>,
    pub duration: Duration,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CollectionProbe {
    pub collection_nodes: usize,
    pub source: Option<BackendLocator>,
    pub queries: Vec<CollectionQueryProbe>,
}

#[derive(Clone, Debug)]
pub struct TableProbe {
    pub source: BackendLocator,
    pub rows: Option<i32>,
    pub columns: Option<i32>,
    pub sampled_cells: usize,
    pub duration: Duration,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DocumentProbe {
    pub unavailable_fields: Vec<&'static str>,
    pub locator: Option<BackendLocator>,
    pub document_interface: bool,
    pub text_interface: bool,
    pub hypertext_interface: bool,
    pub locale: Option<String>,
    pub current_page: Option<i32>,
    pub page_count: Option<i32>,
    pub attributes: std::collections::HashMap<String, String>,
    /// Public Text defaults, not a complete inventory of per-range attributes.
    /// None is unread/unexposed/failed; Some(empty) is an authoritative empty read.
    pub text_default_attributes: Option<Box<std::collections::HashMap<String, String>>>,
    pub character_count: Option<i32>,
    pub hyperlink_count: Option<i32>,
}

/// Generic accessibility metadata used by the external-modality resolver.
/// It deliberately contains protocol facts, not application-specific meaning.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModalityMetadataProbe {
    pub locator: Option<BackendLocator>,
    pub accessible_attributes: std::collections::HashMap<String, String>,
    pub document_attributes: std::collections::HashMap<String, String>,
    pub hyperlink_uris: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRangeRead {
    pub start: i32,
    pub end: i32,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct RelationEnrichmentMetrics {
    pub candidate_nodes: usize,
    pub rpc_count: usize,
    pub relations_found: usize,
    pub unresolved_targets: usize,
    pub unavailable_nodes: usize,
    pub duration: Duration,
}

impl EventSubscription {
    #[cfg(any(target_os = "macos", windows))]
    pub(super) fn unavailable(capacity: usize) -> Self {
        let (_, receiver) = tokio::sync::mpsc::channel(capacity.max(1));
        Self {
            receiver,
            statistics: Arc::default(),
            resync_required: Arc::default(),
            dropped: Arc::default(),
            notify: Arc::default(),
            producer: None,
        }
    }

    /// Retire the producer owned by this application view and observe its exit.
    /// Receiver closure is an independent wakeup for the producer; abort is a
    /// bounded fallback, never a semantic cancellation mechanism.
    pub async fn shutdown(&mut self) -> bool {
        self.receiver.close();
        let graceful = if let Some(mut producer) = self.producer.take() {
            match tokio::time::timeout(Duration::from_millis(250), &mut producer).await {
                Ok(result) => result.is_ok(),
                Err(_) => {
                    producer.abort();
                    let _ = producer.await;
                    false
                }
            }
        } else {
            true
        };
        while self.receiver.try_recv().is_ok() {}
        self.resync_required.store(false, Ordering::Release);
        self.dropped.store(0, Ordering::Release);
        graceful
    }

    pub fn producer_owned(&self) -> bool {
        self.producer.is_some()
    }

    pub fn producer_active(&self) -> bool {
        self.producer
            .as_ref()
            .is_some_and(|producer| !producer.is_finished())
    }

    pub fn statistics(&self) -> serde_json::Value {
        let s = &self.statistics;
        serde_json::json!({"received": s.received.load(Ordering::Relaxed), "dequeued": s.dequeued.load(Ordering::Relaxed),
            "dropped": s.dropped.load(Ordering::Relaxed), "high_water": s.high_water.load(Ordering::Relaxed),
            "resync_requests": s.resync_requests.load(Ordering::Relaxed)})
    }
    pub fn queue_depth(&self) -> usize {
        self.receiver.len()
    }

    pub fn capacity(&self) -> usize {
        self.receiver.max_capacity()
    }

    pub async fn recv(&mut self) -> Option<EventDelivery> {
        loop {
            if let Some(resync) = self.take_resync() {
                return Some(resync);
            }
            tokio::select! {
                event = self.receiver.recv() => {
                    if event.is_some() { self.statistics.dequeued.fetch_add(1, Ordering::Relaxed); }
                    return event.map(EventDelivery::Event);
                },
                _ = self.notify.notified() => {
                    // A notification permit may outlive the flag consumption
                    // when the owner observed overflow before awaiting here.
                    // It is not an event-stream closure; loop and re-check.
                }
            }
        }
    }

    pub fn try_recv(
        &mut self,
    ) -> Result<crate::events::NormalizedEvent, tokio::sync::mpsc::error::TryRecvError> {
        let event = self.receiver.try_recv();
        if event.is_ok() {
            self.statistics.dequeued.fetch_add(1, Ordering::Relaxed);
        }
        event
    }

    pub fn take_resync(&self) -> Option<EventDelivery> {
        self.resync_required.swap(false, Ordering::AcqRel).then(|| {
            self.statistics
                .resync_requests
                .fetch_add(1, Ordering::Relaxed);
            EventDelivery::ResyncRequired {
                dropped: self.dropped.swap(0, Ordering::AcqRel),
            }
        })
    }
}

impl Drop for EventSubscription {
    fn drop(&mut self) {
        self.receiver.close();
        if let Some(producer) = self.producer.take() {
            producer.abort();
        }
    }
}

pub const DEFAULT_TREE_READ_CONCURRENCY: usize = 4;

impl AtspiBackend {
    /// Bound independent sibling metadata reads, never the output node set.
    pub fn with_tree_read_concurrency(mut self, concurrency: usize) -> Self {
        self.tree_read_concurrency = concurrency.max(1);
        self
    }

    pub fn operation_timeout(&self) -> Duration {
        self.operation_timeout
    }

    pub async fn connect(operation_timeout: Duration) -> Result<Self, BackendError> {
        let environment = SessionEnvironment::detect();
        let _session_connection =
            tokio::time::timeout(operation_timeout, zbus::Connection::session())
                .await
                .map_err(|_| {
                    timeout_error(
                        operation_timeout,
                        "connect session D-Bus",
                        "desktop-session",
                    )
                })?
                .map_err(|source| BackendError::NoDesktopSession {
                    environment: environment.summary(),
                    source: Box::new(source),
                })?;
        let connection = tokio::time::timeout(operation_timeout, AccessibilityConnection::new())
            .await
            .map_err(|_| timeout_error(operation_timeout, "connect AT-SPI bus", "desktop-session"))?
            .map_err(|source| BackendError::AtspiUnavailable {
                environment: environment.summary(),
                source,
            })?;
        Ok(Self {
            tree_read_concurrency: DEFAULT_TREE_READ_CONCURRENCY,
            connection,
            operation_timeout,
            application_peers: Arc::default(),
            application_peer_addresses: Arc::default(),
        })
    }

    // Registry and owner checks stay on the bus. Application objects may use
    // their public peer endpoint so modal callbacks cannot block bus dispatch.
    async fn negotiate_peer(&self, application: &BackendLocator) {
        let owner = application.bus_name().to_string();
        if self
            .application_peers
            .lock()
            .expect("peer cache")
            .contains_key(&owner)
        {
            return;
        }
        let result = tokio::time::timeout(self.operation_timeout, async {
            let proxy =
                atspi::proxy::application::ApplicationProxy::builder(self.connection.connection())
                    .destination(application.bus_name())?
                    .path(application.object_path())?
                    .cache_properties(zbus::proxy::CacheProperties::No)
                    .build()
                    .await?;
            let address = proxy.get_application_bus_address().await?;
            if address.is_empty() {
                return Ok::<_, zbus::Error>(None);
            }
            // Only the public provider's local Unix endpoint is accepted.
            if !address.starts_with("unix:") || address.contains(';') {
                return Err(zbus::Error::Failure(
                    "nonlocal application peer refused".into(),
                ));
            }
            let peer = zbus::connection::Builder::address(address.as_str())?
                .p2p()
                .build()
                .await?;
            // Bind the connection to the exact root advertised by this owner.
            let root = atspi::proxy::accessible::AccessibleProxy::builder(&peer)
                .destination(application.bus_name())?
                .path(application.object_path())?
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await?;
            root.get_role().await?;
            Ok(Some((peer, address)))
        })
        .await;
        match result {
            Ok(Ok(Some((peer, address)))) => {
                self.application_peer_addresses
                    .lock()
                    .expect("peer address cache")
                    .insert(owner.clone(), address);
                self.application_peers
                    .lock()
                    .expect("peer cache")
                    .insert(owner, peer);
            }
            Ok(Ok(None)) => {}
            _ => warn!("public application peer unavailable; retaining bus transport"),
        }
    }

    async fn accessible_proxy<'a>(
        &self,
        object: &'a ObjectRefOwned,
    ) -> Result<atspi::proxy::accessible::AccessibleProxy<'a>, atspi::AtspiError> {
        let connection = object
            .name_as_str()
            .and_then(|name| {
                self.application_peers
                    .lock()
                    .expect("peer cache")
                    .get(name)
                    .cloned()
            })
            .unwrap_or_else(|| self.connection.connection().clone());
        object.as_accessible_proxy(&connection).await
    }

    pub async fn applications(&self) -> Result<Vec<ApplicationRef>, BackendError> {
        let root = atspi_operation(
            self.operation_timeout,
            "create registry root proxy",
            "atspi-registry",
            self.connection.root_accessible_on_registry(),
        )
        .await?;
        let children = dbus_operation(
            self.operation_timeout,
            "enumerate applications",
            "atspi-registry",
            root.get_children(),
        )
        .await?;

        let mut applications = Vec::with_capacity(children.len());
        for object in children {
            if object.is_null() {
                continue;
            }
            let Some(id) = node_id_from_ref(&object) else {
                continue;
            };
            self.negotiate_peer(&id).await;
            match self.accessible_proxy(&object).await {
                Ok(proxy) => {
                    let name = dbus_operation(
                        self.operation_timeout,
                        "read application name",
                        &id.encode(),
                        proxy.name(),
                    )
                    .await
                    .unwrap_or_else(|_| "<unnamed application>".to_owned());
                    applications.push(ApplicationRef {
                        index: applications.len() + 1,
                        name,
                        backend_locator: id,
                    });
                }
                Err(error) => warn!(%error, "skipping stale AT-SPI application object"),
            }
        }

        Ok(applications)
    }

    /// Check whether the exact unique D-Bus owner captured by a backend
    /// locator still exists. The AT-SPI registry can briefly retain a dead
    /// application object, so registry membership alone is not a sufficient
    /// operation-liveness signal during application replacement.
    pub async fn locator_owner_available(
        &self,
        locator: &BackendLocator,
    ) -> Result<bool, BackendError> {
        let bus = zbus::fdo::DBusProxy::new(self.connection.connection())
            .await
            .map_err(|error| BackendError::SemanticCache(error.to_string()))?;
        let name = zbus::names::BusName::try_from(locator.bus_name())
            .map_err(|error| BackendError::SemanticCache(error.to_string()))?;
        tokio::time::timeout(self.operation_timeout, bus.name_has_owner(name))
            .await
            .map_err(|_| {
                timeout_error(
                    self.operation_timeout,
                    "check exact locator owner",
                    locator.encode(),
                )
            })?
            .map_err(|error| BackendError::SemanticCache(error.to_string()))
    }

    /// Resolve the process identity of the exact AT-SPI bus owner captured by
    /// a locator. This is used only to map an accessible top-level Window to a
    /// native window; it never selects an application by name or title.
    pub async fn locator_process_id(&self, locator: &BackendLocator) -> Result<u32, BackendError> {
        let bus = zbus::fdo::DBusProxy::new(self.connection.connection())
            .await
            .map_err(|error| BackendError::SemanticCache(error.to_string()))?;
        let name = zbus::names::BusName::try_from(locator.bus_name())
            .map_err(|error| BackendError::SemanticCache(error.to_string()))?;
        tokio::time::timeout(
            self.operation_timeout,
            bus.get_connection_unix_process_id(name),
        )
        .await
        .map_err(|_| {
            timeout_error(
                self.operation_timeout,
                "resolve AT-SPI owner process identity",
                locator.encode(),
            )
        })?
        .map_err(|error| BackendError::SemanticCache(error.to_string()))
    }

    /// Read screen-space component bounds for a presentation-side spatial
    /// probe. Callers are responsible for applying a bounded candidate budget;
    /// this method does not mutate semantic identity or capabilities.
    pub async fn probe_geometry(
        &self,
        locator: &BackendLocator,
    ) -> Result<Option<Geometry>, BackendError> {
        let encoded_id = locator.encode();
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        Ok(read_geometry(self.operation_timeout, &encoded_id, &proxy).await)
    }

    pub async fn probe_cache(
        &self,
        application: &ApplicationRef,
    ) -> Result<CacheFetch, BackendError> {
        tokio::time::timeout(
            self.operation_timeout,
            fetch_cache(
                self.connection.connection(),
                application.backend_locator.bus_name(),
            ),
        )
        .await
        .map_err(|_| {
            timeout_error(
                self.operation_timeout,
                "AT-SPI Cache.GetItems",
                application.backend_locator.encode(),
            )
        })?
        .map_err(|error| BackendError::CacheBootstrap(error.to_string()))
    }

    pub async fn probe_collection(
        &self,
        application: &ApplicationRef,
    ) -> Result<CollectionProbe, BackendError> {
        let fetch = self.probe_cache(application).await?;
        let collection_nodes: Vec<_> = fetch
            .records
            .iter()
            .filter(|record| record.interfaces.contains(Interface::Collection))
            .map(|record| record.locator.clone())
            .collect();
        let Some(source) = collection_nodes
            .iter()
            .find(|locator| **locator == application.backend_locator)
            .cloned()
            .or_else(|| collection_nodes.first().cloned())
        else {
            return Ok(CollectionProbe {
                collection_nodes: 0,
                source: None,
                queries: Vec::new(),
            });
        };
        let proxy = CollectionProxy::builder(self.connection.connection())
            .destination(source.bus_name())
            .and_then(|builder| builder.path(source.object_path()))
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
            .build()
            .await
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
        let queries = vec![
            (
                "buttons",
                ObjectMatchRule::builder()
                    .roles(&[Role::Button, Role::PushButtonMenu], MatchType::Any)
                    .build(),
            ),
            (
                "text-inputs",
                ObjectMatchRule::builder()
                    .roles(
                        &[Role::Entry, Role::PasswordText, Role::Text],
                        MatchType::Any,
                    )
                    .build(),
            ),
            (
                "checkboxes",
                ObjectMatchRule::builder()
                    .roles(&[Role::CheckBox], MatchType::Any)
                    .build(),
            ),
            (
                "focusable",
                ObjectMatchRule::builder()
                    .states([State::Focusable], MatchType::All)
                    .build(),
            ),
        ];
        let mut results = Vec::new();
        for (query, rule) in queries {
            let started = Instant::now();
            let result = tokio::time::timeout(
                self.operation_timeout,
                proxy.get_matches(rule, SortOrder::Canonical, 0, false),
            )
            .await;
            let (count, error) = match result {
                Ok(Ok(objects)) => (Some(objects.len()), None),
                Ok(Err(error)) => (None, Some(error.to_string())),
                Err(_) => (None, Some("operation timed out".to_owned())),
            };
            results.push(CollectionQueryProbe {
                query,
                count,
                duration: started.elapsed(),
                error,
            });
        }
        let current_path = ObjectPath::try_from(source.object_path())
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
        let any = ObjectMatchRule::default();
        let started = Instant::now();
        let result = tokio::time::timeout(
            self.operation_timeout,
            proxy.get_matches_from(
                &current_path,
                any.clone(),
                SortOrder::Canonical,
                TreeTraversalType::Inorder,
                8,
                false,
            ),
        )
        .await;
        let (count, error) = match result {
            Ok(Ok(objects)) => (Some(objects.len()), None),
            Ok(Err(error)) => (None, Some(error.to_string())),
            Err(_) => (None, Some("operation timed out".to_owned())),
        };
        results.push(CollectionQueryProbe {
            query: "matches-from",
            count,
            duration: started.elapsed(),
            error,
        });
        let started = Instant::now();
        let result = tokio::time::timeout(
            self.operation_timeout,
            proxy.get_matches_to(
                &current_path,
                any,
                SortOrder::Canonical,
                TreeTraversalType::Inorder,
                false,
                8,
                false,
            ),
        )
        .await;
        let (count, error) = match result {
            Ok(Ok(objects)) => (Some(objects.len()), None),
            Ok(Err(error)) => (None, Some(error.to_string())),
            Err(_) => (None, Some("operation timed out".to_owned())),
        };
        results.push(CollectionQueryProbe {
            query: "matches-to",
            count,
            duration: started.elapsed(),
            error,
        });
        let started = Instant::now();
        let active =
            tokio::time::timeout(self.operation_timeout, proxy.get_active_descendant()).await;
        results.push(CollectionQueryProbe {
            query: "active-descendant",
            count: active
                .as_ref()
                .ok()
                .and_then(|result| result.as_ref().ok())
                .map(|_| 1),
            duration: started.elapsed(),
            error: match active {
                Ok(Ok(_)) => None,
                Ok(Err(error)) => Some(error.to_string()),
                Err(_) => Some("operation timed out".to_owned()),
            },
        });
        Ok(CollectionProbe {
            collection_nodes: collection_nodes.len(),
            source: Some(source),
            queries: results,
        })
    }

    pub async fn probe_tables(&self, cache: &SemanticCache) -> Vec<TableProbe> {
        let mut probes = Vec::new();
        for node in cache.nodes().filter(|node| {
            node.role == SemanticRole::Table
                && node
                    .debug
                    .interfaces
                    .iter()
                    .any(|interface| interface == "Table")
        }) {
            let started = Instant::now();
            let locator = node.backend_locator.clone();
            let result = async {
                let proxy = TableProxy::builder(self.connection.connection())
                    .destination(locator.bus_name())?
                    .path(locator.object_path())?
                    .build()
                    .await?;
                let rows = tokio::time::timeout(self.operation_timeout, proxy.n_rows())
                    .await
                    .ok()
                    .and_then(Result::ok);
                let columns = tokio::time::timeout(self.operation_timeout, proxy.n_columns())
                    .await
                    .ok()
                    .and_then(Result::ok);
                let mut sampled = 0;
                for row in 0..rows.unwrap_or(0).clamp(0, 3) {
                    for column in 0..columns.unwrap_or(0).clamp(0, 3) {
                        if tokio::time::timeout(
                            self.operation_timeout,
                            proxy.get_accessible_at(row, column),
                        )
                        .await
                        .is_ok_and(|result| result.is_ok())
                        {
                            sampled += 1;
                        }
                    }
                }
                Ok::<_, zbus::Error>((rows, columns, sampled))
            }
            .await;
            let (rows, columns, sampled_cells, error) = match result {
                Ok((rows, columns, sampled)) => (rows, columns, sampled, None),
                Err(error) => (None, None, 0, Some(error.to_string())),
            };
            probes.push(TableProbe {
                source: locator,
                rows,
                columns,
                sampled_cells,
                duration: started.elapsed(),
                error,
            });
        }
        probes
    }

    pub async fn bootstrap_application(
        &self,
        application: &ApplicationRef,
        options: InspectOptions,
        strategy: BootstrapStrategy,
    ) -> Result<BootstrapResult, BackendError> {
        let started = Instant::now();
        if strategy != BootstrapStrategy::Walk && !options.verbose {
            match self
                .bootstrap_from_cache(application, options, started)
                .await
            {
                Ok(result) => return Ok(result),
                Err(error) if strategy == BootstrapStrategy::Cache => return Err(error),
                Err(error) => {
                    let reason = error.to_string();
                    let (root, walk) = self
                        .inspect_application_profiled(application, options)
                        .await?;
                    return Ok(BootstrapResult {
                        metrics: BootstrapMetrics {
                            strategy: BootstrapUsed::Walk,
                            walk: Some(walk),
                            node_count: semantic_node_count(&root),
                            cache_format: None,
                            cache_items: 0,
                            cache_rpc: Duration::ZERO,
                            enrichment: Duration::ZERO,
                            enrichment_rpc_count: 0,
                            reconstruction: Duration::ZERO,
                            total: started.elapsed(),
                            orphans_ignored: 0,
                            fallback_reason: Some(reason),
                        },
                        root,
                    });
                }
            }
        }

        let (root, walk) = self
            .inspect_application_profiled(application, options)
            .await?;
        Ok(BootstrapResult {
            metrics: BootstrapMetrics {
                strategy: BootstrapUsed::Walk,
                walk: Some(walk),
                node_count: semantic_node_count(&root),
                cache_format: None,
                cache_items: 0,
                cache_rpc: Duration::ZERO,
                enrichment: Duration::ZERO,
                enrichment_rpc_count: 0,
                reconstruction: Duration::ZERO,
                total: started.elapsed(),
                orphans_ignored: 0,
                fallback_reason: (strategy == BootstrapStrategy::Auto && options.verbose)
                    .then(|| "verbose inspection uses recursive debug path".to_owned()),
            },
            root,
        })
    }

    async fn bootstrap_from_cache(
        &self,
        application: &ApplicationRef,
        options: InspectOptions,
        started: Instant,
    ) -> Result<BootstrapResult, BackendError> {
        let fetch = self.probe_cache(application).await?;
        if fetch.records.is_empty() {
            return Err(BackendError::CacheBootstrap(
                "Cache.GetItems returned no records".to_owned(),
            ));
        }
        let cache_items = fetch.records.len();
        let cache_format = fetch.format;
        let cache_rpc = fetch.rpc_duration;
        let enrichment_started = Instant::now();
        let mut records = fetch.records;
        let mut root_relationship_rpc_count = 0;
        if let Ok(proxy) = object_ref_from_id(&application.backend_locator)?
            .as_accessible_proxy(self.connection.connection())
            .await
        {
            root_relationship_rpc_count = 1;
            if let Ok(root_children) = dbus_operation(
                self.operation_timeout,
                "read application root children for cache reconstruction",
                &application.backend_locator.encode(),
                proxy.get_children(),
            )
            .await
            {
                repair_root_relationships(
                    &mut records,
                    &application.backend_locator,
                    &root_children,
                );
            }
        }
        let (records, enrichment_rpc_count) = enrich_records(
            self.connection.connection().clone(),
            self.operation_timeout,
            records,
        )
        .await;
        let enrichment_rpc_count = enrichment_rpc_count + root_relationship_rpc_count;
        let enrichment = enrichment_started.elapsed();
        let reconstruction_started = Instant::now();
        let (root, stats) = reconstruct_tree(records, &application.backend_locator, options)
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
        let reconstruction = reconstruction_started.elapsed();
        Ok(BootstrapResult {
            metrics: BootstrapMetrics {
                strategy: BootstrapUsed::Cache,
                walk: None,
                node_count: semantic_node_count(&root),
                cache_format: Some(cache_format),
                cache_items,
                cache_rpc,
                enrichment,
                enrichment_rpc_count,
                reconstruction,
                total: started.elapsed(),
                orphans_ignored: stats.orphans_ignored,
                fallback_reason: None,
            },
            root,
        })
    }

    pub fn select_application<'a>(
        applications: &'a [ApplicationRef],
        name: Option<&str>,
        index: Option<usize>,
    ) -> Result<&'a ApplicationRef, BackendError> {
        if let Some(index) = index {
            return applications
                .iter()
                .find(|app| app.index == index)
                .ok_or(BackendError::ApplicationIndexNotFound(index));
        }

        let selector = name.ok_or(BackendError::NoApplications)?;
        let selector_lower = selector.to_lowercase();
        let exact: Vec<_> = applications
            .iter()
            .filter(|app| app.name.to_lowercase() == selector_lower)
            .collect();
        match exact.as_slice() {
            [app] => return Ok(app),
            [] => {}
            _ => {
                return Err(BackendError::AmbiguousApplication {
                    selector: selector.to_owned(),
                    matches: exact
                        .iter()
                        .map(|app| format!("#{} {}", app.index, app.name))
                        .collect::<Vec<_>>()
                        .join(", "),
                });
            }
        }

        let matches: Vec<_> = applications
            .iter()
            .filter(|app| app.name.to_lowercase().contains(&selector_lower))
            .collect();
        match matches.as_slice() {
            [] => Err(BackendError::ApplicationNotFound(selector.to_owned())),
            [app] => Ok(app),
            _ => Err(BackendError::AmbiguousApplication {
                selector: selector.to_owned(),
                matches: matches
                    .iter()
                    .map(|app| format!("#{} {}", app.index, app.name))
                    .collect::<Vec<_>>()
                    .join(", "),
            }),
        }
    }

    pub async fn inspect_application(
        &self,
        application: &ApplicationRef,
        options: InspectOptions,
    ) -> Result<SemanticNode, BackendError> {
        self.inspect_application_profiled(application, options)
            .await
            .map(|(root, _)| root)
    }

    async fn inspect_application_profiled(
        &self,
        application: &ApplicationRef,
        options: InspectOptions,
    ) -> Result<(SemanticNode, super::bootstrap::WalkMetrics), BackendError> {
        let started = Instant::now();
        let mut context = TraversalContext {
            options,
            visited: HashSet::new(),
            nodes: 0,
            runtime_ids: RuntimeIdAllocator::default(),
            timing: Default::default(),
        };
        let root = self
            .build_node(
                object_ref_from_id(&application.backend_locator)?,
                0,
                None,
                &mut context,
            )
            .await?;
        context.timing.nodes = context.nodes;
        context.timing.walk_wall_ms = started.elapsed().as_secs_f64() * 1000.0;
        context.timing.read_groups_overlap = true;
        Ok((root, context.timing))
    }

    pub async fn refresh_node(
        &self,
        locator: &BackendLocator,
        verbose: bool,
    ) -> Result<SemanticNode, BackendError> {
        let mut node = self
            .refresh_subtree(
                locator,
                InspectOptions {
                    verbose,
                    max_depth: 0,
                    max_nodes: 1,
                },
            )
            .await?;
        // Node-only traversal limits do not truncate the retained cache tree.
        // Attribute failures still belong to this fresh property's provenance.
        node.truncations.retain(|truncation| {
            matches!(
                truncation,
                TreeTruncation::ReadFailure { .. } | TreeTruncation::OperationTimeout { .. }
            )
        });
        Ok(node)
    }

    /// Request semantic focus through the public AT-SPI Component interface.
    /// Callers must refresh and verify the resulting Focused state before any
    /// native-input fallback is allowed.
    pub async fn focus_node(&self, locator: &BackendLocator) -> Result<(), BackendError> {
        let encoded_id = locator.encode();
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create interface proxies for focus",
            &encoded_id,
            proxy.proxies(),
        )
        .await?;
        let component = atspi_operation(
            self.operation_timeout,
            "create Component proxy for focus",
            &encoded_id,
            proxies.component(),
        )
        .await?;
        let accepted = dbus_operation(
            self.operation_timeout,
            "request semantic focus",
            &encoded_id,
            component.grab_focus(),
        )
        .await?;
        if accepted {
            Ok(())
        } else {
            Err(BackendError::FocusRejected(encoded_id))
        }
    }

    /// Read one object's AT-SPI RelationSet without traversing its subtree.
    pub async fn relations(
        &self,
        locator: &BackendLocator,
    ) -> Result<Vec<BackendRelation>, BackendError> {
        fetch_relation_set(
            self.connection.connection(),
            self.operation_timeout,
            locator,
        )
        .await
    }

    /// Lazily enrich only requested arena nodes. The caller remains the sole
    /// semantic-cache writer; spawned tasks perform remote reads only.
    pub async fn enrich_relations(
        &self,
        cache: &mut SemanticCache,
        candidates: &[RuntimeNodeId],
    ) -> RelationEnrichmentMetrics {
        let started = Instant::now();
        let mut tasks = tokio::task::JoinSet::new();
        let mut metrics = RelationEnrichmentMetrics {
            candidate_nodes: candidates.len(),
            ..Default::default()
        };
        for id in candidates {
            if !matches!(cache.relation_state(*id), Some(RelationState::Unknown)) {
                continue;
            }
            let Some(node) = cache.node(*id) else {
                continue;
            };
            let id = *id;
            let locator = node.backend_locator.clone();
            let connection = self.connection.connection().clone();
            let timeout = self.operation_timeout;
            tasks.spawn(async move {
                let result = fetch_relation_set(&connection, timeout, &locator).await;
                (id, result)
            });
        }
        while let Some(result) = tasks.join_next().await {
            let Ok((id, result)) = result else {
                metrics.unavailable_nodes += 1;
                continue;
            };
            metrics.rpc_count += 1;
            match result {
                Ok(relations) => {
                    metrics.relations_found += relations.len();
                    let targets = relations
                        .iter()
                        .map(|relation| relation.targets.len())
                        .sum::<usize>();
                    if cache.set_relations(id, relations).is_err() {
                        metrics.unavailable_nodes += 1;
                        continue;
                    }
                    let resolved = match cache.relation_state(id) {
                        Some(RelationState::Known(relations)) => relations
                            .iter()
                            .flat_map(|relation| &relation.targets)
                            .filter(|target| target.runtime_id.is_some())
                            .count(),
                        _ => 0,
                    };
                    metrics.unresolved_targets += targets.saturating_sub(resolved);
                }
                Err(_) => {
                    let _ = cache.mark_relations_unavailable(id);
                    metrics.unavailable_nodes += 1;
                }
            }
        }
        metrics.duration = started.elapsed();
        metrics
    }

    /// Read the complete authoritative value used to seed a local edit buffer.
    /// Password nodes are rejected before the Text interface is accessed.
    pub async fn read_full_editable_text(
        &self,
        locator: &BackendLocator,
    ) -> Result<String, BackendError> {
        self.validate_plain_editable_text(locator).await?;
        self.read_authoritative_text(locator).await
    }

    /// Observe literal insert/delete payloads without exporting any unrelated
    /// node's text. Fresh Text readback must still match the entire projection.
    pub async fn observe_text_readback(
        &self,
        locator: &BackendLocator,
    ) -> Result<TextReadbackObservation, BackendError> {
        self.validate_plain_text_readback(locator).await?;
        let encoded = locator.encode();
        // Use a plain public bus connection: an SDK peer-listener task would
        // otherwise outlive this short operation-scoped subscription.
        let session = dbus_operation(
            self.operation_timeout,
            "connect text observer session",
            &encoded,
            zbus::Connection::session(),
        )
        .await?;
        let bus_error = |error: zbus::Error| BackendError::EventStream(error.into());
        let bus = atspi::proxy::bus::BusProxy::new(&session)
            .await
            .map_err(bus_error)?;
        let address = dbus_operation(
            self.operation_timeout,
            "locate text observer bus",
            &encoded,
            bus.get_address(),
        )
        .await?;
        let connection = dbus_operation(
            self.operation_timeout,
            "connect operation text observer",
            &encoded,
            async {
                zbus::connection::Builder::address(address.as_str())?
                    .build()
                    .await
            },
        )
        .await?;
        if connection.server_guid() != self.connection.connection().server_guid() {
            return Err(BackendError::SemanticCache(
                "Text observer bus changed".into(),
            ));
        }
        let rule = zbus::MatchRule::builder()
            .msg_type(MessageType::Signal)
            .sender(locator.bus_name())
            .map_err(bus_error)?
            .path(locator.object_path())
            .map_err(bus_error)?
            .interface("org.a11y.atspi.Event.Object")
            .map_err(bus_error)?
            .member("TextChanged")
            .map_err(bus_error)?
            .build();
        let mut stream = MessageStream::for_match_rule(rule, &connection, None)
            .await
            .map_err(bus_error)?;
        let registry = atspi::proxy::registry::RegistryProxy::new(&connection)
            .await
            .map_err(bus_error)?;
        dbus_operation(
            self.operation_timeout,
            "register operation text events",
            &encoded,
            registry.register_event("object:text-changed"),
        )
        .await?;
        // The reply's sender serial is a fence: pre-baseline signals cannot
        // certify this operation even if they were buffered during setup.
        let baseline = dbus_operation(
            self.operation_timeout,
            "read text observation baseline",
            &encoded,
            connection.call_method(
                Some(locator.bus_name()),
                locator.object_path(),
                Some("org.a11y.atspi.Text"),
                "GetText",
                &(0_i32, -1_i32),
            ),
        )
        .await?;
        if baseline.header().sender().map(|s| s.as_str()) != Some(locator.bus_name()) {
            return Err(BackendError::SemanticCache(
                "Text baseline sender changed".into(),
            ));
        }
        let fence = baseline.primary_header().serial_num().get();
        let initial = baseline.body().deserialize::<String>().map_err(bus_error)?;
        let proof = Arc::new(std::sync::Mutex::new(TextChangeProof::new(initial)));
        let writer = proof.clone();
        let producer = tokio::spawn(async move {
            // Own the connection until cancellation; registration is scoped to
            // this client and never deregisters the normal semantic subscriber.
            let _connection = connection;
            while let Some(message) = stream.next().await {
                let Ok(message) = message else {
                    writer.lock().expect("text evidence").fail();
                    return;
                };
                let delta = message
                    .primary_header()
                    .serial_num()
                    .get()
                    .wrapping_sub(fence);
                if delta == 0 || delta >= (1_u32 << 31) {
                    continue;
                }
                match Event::try_from(&message) {
                    Ok(Event::Object(ObjectEvents::TextChanged(event))) => {
                        writer.lock().expect("text evidence").apply(
                            event.operation == atspi::Operation::Insert,
                            event.start_pos,
                            event.length,
                            event.text,
                        );
                    }
                    _ => {
                        writer.lock().expect("text evidence").fail();
                        return;
                    }
                }
            }
            writer.lock().expect("text evidence").fail();
        });
        Ok(TextReadbackObservation {
            locator: locator.clone(),
            proof,
            producer,
        })
    }

    /// Read a fresh complete value from the public AT-SPI Text interface.
    ///
    /// The readback target may differ from the node exposing EditableText (for
    /// example, a semantic ComboBox container with a Text-bearing descendant),
    /// so this method deliberately validates readable plain text rather than a
    /// mutation capability. Password nodes remain unavailable.
    pub async fn read_authoritative_text(
        &self,
        locator: &BackendLocator,
    ) -> Result<String, BackendError> {
        let (encoded_id, object) = self.validate_plain_text_readback(locator).await?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create interface proxies for text read",
            &encoded_id,
            proxy.proxies(),
        )
        .await?;
        let text = atspi_operation(
            self.operation_timeout,
            "create Text proxy for complete edit value",
            &encoded_id,
            proxies.text(),
        )
        .await?;
        let count = dbus_operation(
            self.operation_timeout,
            "read complete editable character count",
            &encoded_id,
            text.character_count(),
        )
        .await?;
        dbus_operation(
            self.operation_timeout,
            "read complete editable text",
            &encoded_id,
            text.get_text(0, count.max(0)),
        )
        .await
    }

    /// Public character offsets, never byte offsets or selected-child indices.
    pub async fn text_selections(
        &self,
        locator: &BackendLocator,
    ) -> Result<Vec<(i32, i32)>, BackendError> {
        let (id, object) = self.validate_plain_text_readback(locator).await?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "selection proxies",
            &id,
            proxy.proxies(),
        )
        .await?;
        let text = atspi_operation(
            self.operation_timeout,
            "selection Text proxy",
            &id,
            proxies.text(),
        )
        .await?;
        let count = dbus_operation(
            self.operation_timeout,
            "text selection count",
            &id,
            text.get_n_selections(),
        )
        .await?;
        if !(0..=64).contains(&count) {
            return Err(BackendError::ComplexTextIncomplete(id));
        }
        let mut ranges = Vec::new();
        for index in 0..count {
            ranges.push(
                dbus_operation(
                    self.operation_timeout,
                    "text selection range",
                    &id,
                    text.get_selection(index),
                )
                .await?,
            );
        }
        Ok(ranges)
    }

    pub async fn replace_text_range(
        &self,
        locator: &BackendLocator,
        expected: &str,
        start: usize,
        end: usize,
        replacement: &str,
    ) -> Result<String, BackendError> {
        let id = locator.encode();
        let fresh = self.refresh_node(locator, false).await?;
        if fresh.text_input_kind != Some(TextInputKind::Plain)
            || !fresh.states.contains(&SemanticState::Editable)
            || fresh.states.contains(&SemanticState::ReadOnly)
            || !fresh.debug.interfaces.iter().any(|i| i == "EditableText")
        {
            return Err(BackendError::TextEditUnsupported(id));
        }
        let current = self.read_authoritative_text(locator).await?;
        if current != expected {
            return Err(BackendError::ComplexTextConflict(id));
        }
        let count = current.chars().count();
        if start > end
            || end > count
            || end > i32::MAX as usize
            || current.len().saturating_add(replacement.len()) > external_text_limit()
        {
            return Err(BackendError::ComplexTextIncomplete(id));
        }
        let candidate = current
            .chars()
            .take(start)
            .chain(replacement.chars())
            .chain(current.chars().skip(end))
            .collect::<String>();
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "range edit proxies",
            &id,
            proxy.proxies(),
        )
        .await?;
        let editable = atspi_operation(
            self.operation_timeout,
            "range EditableText proxy",
            &id,
            proxies.editable_text(),
        )
        .await?;
        // Proxy construction is asynchronous; recheck the original text at
        // the last read boundary before the first mutating call.
        if self.read_authoritative_text(locator).await? != expected {
            return Err(BackendError::ComplexTextConflict(id));
        }
        if start != end
            && !dbus_operation(
                self.operation_timeout,
                "delete text range",
                &id,
                editable.delete_text(start as i32, end as i32),
            )
            .await?
        {
            return Err(BackendError::TextUpdateRejected(id));
        }
        if start != end {
            let deleted: String = current
                .chars()
                .take(start)
                .chain(current.chars().skip(end))
                .collect();
            if self.read_authoritative_text(locator).await? != deleted {
                return Err(BackendError::TextUpdateNotVerified(id));
            }
        }
        if !replacement.is_empty()
            && !dbus_operation(
                self.operation_timeout,
                "insert text range",
                &id,
                editable.insert_text(
                    start as i32,
                    replacement,
                    // InsertText length is UTF-8 bytes; position remains a
                    // character offset. A scalar count truncates Chinese input.
                    replacement.len() as i32,
                ),
            )
            .await?
        {
            return Err(BackendError::TextUpdateRejected(id));
        }
        let actual = self.read_authoritative_text(locator).await?;
        if actual != candidate {
            return Err(BackendError::TextUpdateNotVerified(id));
        }
        Ok(actual)
    }

    /// Read complete bounded text for an explicit whole-content replacement.
    /// Formatting and children do not veto the user-requested replacement.
    /// Passwords are rejected before Text access.
    pub async fn read_complete_multiline_text(
        &self,
        locator: &BackendLocator,
    ) -> Result<String, BackendError> {
        let encoded_id = locator.encode();
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let role = dbus_operation(
            self.operation_timeout,
            "validate multiline role",
            &encoded_id,
            proxy.get_role(),
        )
        .await?;
        if role == Role::PasswordText {
            return Err(BackendError::SecretContentDisabled(encoded_id));
        }
        let interfaces = dbus_operation(
            self.operation_timeout,
            "validate multiline interfaces",
            &encoded_id,
            proxy.get_interfaces(),
        )
        .await?;
        let states = dbus_operation(
            self.operation_timeout,
            "validate multiline state",
            &encoded_id,
            proxy.get_state(),
        )
        .await?;
        if !interfaces.contains(Interface::Text)
            || !interfaces.contains(Interface::EditableText)
            || !states.contains(State::Editable)
            || !states.contains(State::MultiLine)
            || states.contains(State::ReadOnly)
        {
            return Err(BackendError::ComplexTextUnsupported(encoded_id));
        }
        let proxies = atspi_operation(
            self.operation_timeout,
            "create multiline interface proxies",
            &encoded_id,
            proxy.proxies(),
        )
        .await?;
        let text = atspi_operation(
            self.operation_timeout,
            "create multiline Text proxy",
            &encoded_id,
            proxies.text(),
        )
        .await?;
        let count = dbus_operation(
            self.operation_timeout,
            "read complete multiline character count",
            &encoded_id,
            text.character_count(),
        )
        .await?;
        if !(0..=external_text_limit() as i32).contains(&count) {
            return Err(BackendError::ComplexTextIncomplete(encoded_id));
        }
        let value = dbus_operation(
            self.operation_timeout,
            "read complete multiline text",
            &encoded_id,
            text.get_text(0, count),
        )
        .await?;
        if value.len() > external_text_limit() || value.chars().count() != count as usize {
            return Err(BackendError::ComplexTextIncomplete(encoded_id));
        }
        Ok(value)
    }

    /// Compare immediately before write, mutate through public EditableText,
    /// then independently read the complete authoritative result.
    pub async fn replace_complete_multiline_text(
        &self,
        locator: &BackendLocator,
        expected: &str,
        candidate: &str,
    ) -> Result<ComplexTextMutation, BackendError> {
        let encoded_id = locator.encode();
        if candidate.len() > external_text_limit()
            || candidate.chars().count() > external_text_limit()
        {
            return Err(BackendError::ComplexTextIncomplete(encoded_id));
        }
        let current = self.read_complete_multiline_text(locator).await?;
        if current != expected {
            return Err(BackendError::ComplexTextConflict(encoded_id));
        }
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create multiline write proxies",
            &encoded_id,
            proxy.proxies(),
        )
        .await?;
        let editable = atspi_operation(
            self.operation_timeout,
            "create multiline EditableText proxy",
            &encoded_id,
            proxies.editable_text(),
        )
        .await?;
        // Keep an existing prefix in place. Providers may retain it even when
        // SetTextContents acknowledges replacing the entire field.
        let suffix = candidate
            .strip_prefix(&current)
            .filter(|suffix| !current.is_empty() && !suffix.is_empty());
        let mut accepted = false;
        if let Some(suffix) = suffix {
            accepted = dbus_operation(
                self.operation_timeout,
                "append missing multiline text",
                &encoded_id,
                editable.insert_text(current.chars().count() as i32, suffix, suffix.len() as i32),
            )
            .await?;
            if !accepted && self.read_complete_multiline_text(locator).await? != expected {
                return Err(BackendError::ComplexTextConflict(encoded_id));
            }
        }
        if !accepted {
            accepted = dbus_operation(
                self.operation_timeout,
                "replace complete multiline text",
                &encoded_id,
                editable.set_text_contents(candidate),
            )
            .await?;
        }
        if !accepted {
            return Err(BackendError::TextUpdateRejected(encoded_id));
        }
        let resulting = self.read_complete_multiline_text(locator).await?;
        Ok(ComplexTextMutation {
            requested: candidate.to_owned(),
            resulting,
        })
    }

    /// Read document metadata without making it a tree-membership or toolkit contract.
    pub async fn probe_document(
        &self,
        locator: &BackendLocator,
    ) -> Result<DocumentProbe, BackendError> {
        let (encoded_id, object, interfaces, role) = self.validate_content_object(locator).await?;
        let mut result = DocumentProbe {
            locator: Some(locator.clone()),
            document_interface: interfaces.contains(Interface::Document),
            text_interface: interfaces.contains(Interface::Text),
            hypertext_interface: interfaces.contains(Interface::Hypertext),
            ..Default::default()
        };
        if role == Role::PasswordText {
            return Err(BackendError::SecretContentDisabled(encoded_id));
        }
        if interfaces.contains(Interface::Document) {
            let proxy = DocumentProxy::builder(self.connection.connection())
                .cache_properties(zbus::proxy::CacheProperties::No)
                .destination(locator.bus_name())
                .and_then(|builder| builder.path(locator.object_path()))
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
                .build()
                .await
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
            result.locale = dbus_operation(
                self.operation_timeout,
                "read Document locale",
                &encoded_id,
                proxy.get_locale(),
            )
            .await
            .inspect_err(|_| {
                result.unavailable_fields.push("locale");
            })
            .ok()
            .and_then(nonempty);
            result.current_page = dbus_operation(
                self.operation_timeout,
                "read Document current page",
                &encoded_id,
                proxy.current_page_number(),
            )
            .await
            .inspect_err(|_| {
                result.unavailable_fields.push("current_page");
            })
            .ok();
            result.page_count = dbus_operation(
                self.operation_timeout,
                "read Document page count",
                &encoded_id,
                proxy.page_count(),
            )
            .await
            .inspect_err(|_| {
                result.unavailable_fields.push("page_count");
            })
            .ok();
            result.attributes = dbus_operation(
                self.operation_timeout,
                "read Document attributes",
                &encoded_id,
                proxy.get_attributes(),
            )
            .await
            .inspect_err(|_| {
                result.unavailable_fields.push("attributes");
            })
            .unwrap_or_default();
        }
        if interfaces.contains(Interface::Text) {
            let proxy = TextProxy::builder(self.connection.connection())
                .cache_properties(zbus::proxy::CacheProperties::No)
                .destination(locator.bus_name())
                .and_then(|builder| builder.path(locator.object_path()))
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
                .build()
                .await
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
            result.character_count = dbus_operation(
                self.operation_timeout,
                "read content character count",
                &encoded_id,
                proxy.character_count(),
            )
            .await
            .inspect_err(|_| {
                result.unavailable_fields.push("character_count");
            })
            .ok();
            result.text_default_attributes = dbus_operation(
                self.operation_timeout,
                "read public Text default attributes",
                &encoded_id,
                proxy.get_default_attribute_set(),
            )
            .await
            .inspect_err(|_| {
                result.unavailable_fields.push("text_default_attributes");
            })
            .ok()
            .map(Box::new);
        }
        if interfaces.contains(Interface::Hypertext) {
            let proxy = HypertextProxy::builder(self.connection.connection())
                .cache_properties(zbus::proxy::CacheProperties::No)
                .destination(locator.bus_name())
                .and_then(|builder| builder.path(locator.object_path()))
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
                .build()
                .await
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
            result.hyperlink_count = dbus_operation(
                self.operation_timeout,
                "read Hypertext link count",
                &encoded_id,
                proxy.get_n_links(),
            )
            .await
            .inspect_err(|_| {
                result.unavailable_fields.push("hyperlink_count");
            })
            .ok();
        }
        drop(object);
        Ok(result)
    }

    /// AT-SPI supplies identity and screen bounds, never image bytes. Deliberately
    /// narrow to static Image roles: ordinary widgets and live canvases refuse.
    pub async fn static_visual_region(
        &self,
        locator: &BackendLocator,
    ) -> Result<crate::modality::acquisition::SemanticVisualRegion, BackendError> {
        use crate::modality::acquisition::{ScreenRegion, SemanticVisualRegion};
        let (id, object, interfaces, role) = self.validate_content_object(locator).await?;
        if role != Role::Image || !interfaces.contains(Interface::Component) {
            return Err(BackendError::SemanticCache(
                "AcquisitionUnavailable: requires an Image with Component bounds".into(),
            ));
        }
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|e| BackendError::ObjectUnavailable(id.clone(), e))?;
        let states = dbus_operation(
            self.operation_timeout,
            "validate visual visibility",
            &id,
            proxy.get_state(),
        )
        .await?;
        if !states.contains(State::Showing)
            || !states.contains(State::Visible)
            || states.contains(State::Defunct)
        {
            return Err(BackendError::SemanticCache(
                "AcquisitionUnavailable: image is not visible and showing".into(),
            ));
        }
        let geometry = read_geometry(self.operation_timeout, &id, &proxy)
            .await
            .ok_or_else(|| {
                BackendError::SemanticCache(
                    "AcquisitionUnavailable: no reliable screen bounds".into(),
                )
            })?;
        let bounds = ScreenRegion {
            x: geometry.x,
            y: geometry.y,
            width: geometry.width,
            height: geometry.height,
        };
        let mut child = object.clone();
        for _ in 0..16 {
            let current = child
                .as_accessible_proxy(self.connection.connection())
                .await
                .map_err(|e| BackendError::ObjectUnavailable(id.clone(), e))?;
            let parent = dbus_operation(
                self.operation_timeout,
                "visual parent",
                &id,
                current.parent(),
            )
            .await?;
            let proxy = parent
                .as_accessible_proxy(self.connection.connection())
                .await
                .map_err(|e| BackendError::ObjectUnavailable(id.clone(), e))?;
            let siblings = dbus_operation(
                self.operation_timeout,
                "visual sibling geometry",
                &id,
                proxy.get_children(),
            )
            .await?;
            if siblings.len() > 128 {
                break;
            }
            for sibling in siblings.iter().filter(|s| **s != child) {
                let other = sibling
                    .as_accessible_proxy(self.connection.connection())
                    .await
                    .map_err(|e| BackendError::ObjectUnavailable(id.clone(), e))?;
                let states = dbus_operation(
                    self.operation_timeout,
                    "visual sibling visibility",
                    &id,
                    other.get_state(),
                )
                .await?;
                if !states.contains(State::Showing) {
                    continue;
                }
                if let Some(g) = read_geometry(self.operation_timeout, &id, &other).await
                    && bounds.overlaps(ScreenRegion {
                        x: g.x,
                        y: g.y,
                        width: g.width,
                        height: g.height,
                    })
                {
                    return Err(BackendError::SemanticCache("AcquisitionUnavailable: overlapping semantic siblings; bounds cannot isolate this Image reliably".into()));
                }
            }
            let role = dbus_operation(
                self.operation_timeout,
                "visual ancestor role",
                &id,
                proxy.get_role(),
            )
            .await?;
            if matches!(role, Role::Frame | Role::Window | Role::Dialog) {
                let g = read_geometry(self.operation_timeout, &id, &proxy)
                    .await
                    .ok_or_else(|| {
                        BackendError::SemanticCache(
                            "AcquisitionUnavailable: no top-level screen geometry".into(),
                        )
                    })?;
                return Ok(SemanticVisualRegion {
                    bounds,
                    window: ScreenRegion {
                        x: g.x,
                        y: g.y,
                        width: g.width,
                        height: g.height,
                    },
                    process_id: {
                        let bus = zbus::fdo::DBusProxy::new(self.connection.connection())
                            .await
                            .map_err(|e| BackendError::ObjectUnavailable(id.clone(), e.into()))?;
                        let name = zbus::names::BusName::try_from(locator.bus_name())
                            .map_err(|e| BackendError::SemanticCache(e.to_string()))?;
                        tokio::time::timeout(
                            self.operation_timeout,
                            bus.get_connection_unix_process_id(name),
                        )
                        .await
                        .map_err(|_| {
                            BackendError::SemanticCache("visual process identity timeout".into())
                        })?
                        .map_err(|e| BackendError::SemanticCache(e.to_string()))?
                    },
                });
            }
            child = parent;
        }
        Err(BackendError::SemanticCache(
            "AcquisitionUnavailable: could not validate visual ancestry within bounds".into(),
        ))
    }

    /// Read only generic AT-SPI metadata that may carry a resource reference.
    pub async fn probe_modality_metadata(
        &self,
        locator: &BackendLocator,
    ) -> Result<ModalityMetadataProbe, BackendError> {
        let (encoded_id, object, interfaces, _role) = self.validate_content_object(locator).await?;
        let accessible = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let accessible_attributes = dbus_operation(
            self.operation_timeout,
            "read modality accessible attributes",
            &encoded_id,
            accessible.get_attributes(),
        )
        .await
        .unwrap_or_default();
        drop(accessible);

        let document_attributes = if interfaces.contains(Interface::Document) {
            let proxy = DocumentProxy::builder(self.connection.connection())
                .cache_properties(zbus::proxy::CacheProperties::No)
                .destination(locator.bus_name())
                .and_then(|builder| builder.path(locator.object_path()))
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
                .build()
                .await
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
            dbus_operation(
                self.operation_timeout,
                "read modality document attributes",
                &encoded_id,
                proxy.get_attributes(),
            )
            .await
            .unwrap_or_default()
        } else {
            Default::default()
        };

        let mut hyperlink_uris = Vec::new();
        if interfaces.contains(Interface::Hyperlink) {
            let proxy = HyperlinkProxy::builder(self.connection.connection())
                .destination(locator.bus_name())
                .and_then(|builder| builder.path(locator.object_path()))
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
            let anchors = dbus_operation(
                self.operation_timeout,
                "read modality hyperlink anchor count",
                &encoded_id,
                proxy.n_anchors(),
            )
            .await
            // A missing count property does not prove GetURI is unavailable.
            // Probe just its first anchor; this is a read, never an Action.
            .unwrap_or(1)
            .clamp(0, 32);
            for index in 0..i32::from(anchors) {
                if let Ok(uri) = dbus_operation(
                    self.operation_timeout,
                    "read modality hyperlink URI",
                    &encoded_id,
                    proxy.get_uri(index),
                )
                .await
                    && !uri.is_empty()
                {
                    hyperlink_uris.push(uri);
                }
            }
        }
        Ok(ModalityMetadataProbe {
            locator: Some(locator.clone()),
            accessible_attributes,
            document_attributes,
            hyperlink_uris,
        })
    }

    /// Read one already-semantic non-password block without re-segmenting it.
    pub async fn read_semantic_text_block(
        &self,
        locator: &BackendLocator,
    ) -> Result<TextRangeRead, BackendError> {
        let (encoded_id, _object, interfaces, _) = self.validate_content_object(locator).await?;
        if !interfaces.contains(Interface::Text) {
            return Err(BackendError::ContentTextUnsupported(encoded_id));
        }
        let proxy = TextProxy::builder(self.connection.connection())
            .cache_properties(zbus::proxy::CacheProperties::No)
            .destination(locator.bus_name())
            .and_then(|builder| builder.path(locator.object_path()))
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
            .build()
            .await
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
        let character_count = dbus_operation(
            self.operation_timeout,
            "read semantic block character count",
            &encoded_id,
            proxy.character_count(),
        )
        .await?
        .max(0);
        let text = dbus_operation(
            self.operation_timeout,
            "read semantic block text",
            &encoded_id,
            // Public end-of-text sentinel avoids cutting a block that grew
            // between CharacterCount and GetText.
            proxy.get_text(0, -1),
        )
        .await?;
        Ok(TextRangeRead {
            start: 0,
            end: character_count,
            text,
        })
    }

    /// Progressively read paragraph ranges from one non-password Text object.
    pub async fn read_content_paragraphs(
        &self,
        locator: &BackendLocator,
        start_offset: i32,
        max_ranges: usize,
    ) -> Result<(i32, Vec<TextRangeRead>), BackendError> {
        let (encoded_id, _object, interfaces, _) = self.validate_content_object(locator).await?;
        if !interfaces.contains(Interface::Text) {
            return Err(BackendError::ContentTextUnsupported(encoded_id));
        }
        let proxy = TextProxy::builder(self.connection.connection())
            .cache_properties(zbus::proxy::CacheProperties::No)
            .destination(locator.bus_name())
            .and_then(|builder| builder.path(locator.object_path()))
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
            .build()
            .await
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
        let character_count = dbus_operation(
            self.operation_timeout,
            "read content character count",
            &encoded_id,
            proxy.character_count(),
        )
        .await?
        .max(0);
        let mut offset = start_offset.clamp(0, character_count);
        let mut ranges = Vec::new();
        while offset < character_count && ranges.len() < max_ranges {
            let (text, start, end) = dbus_operation(
                self.operation_timeout,
                "read semantic paragraph",
                &encoded_id,
                proxy.get_string_at_offset(offset, Granularity::Paragraph),
            )
            .await?;
            if end <= offset {
                // A Text implementation can advertise paragraph granularity
                // while returning a non-advancing range. Fall back to a bounded
                // character chunk; never spin and never fetch an unbounded
                // whole document.
                let chunk_end = offset.saturating_add(4096).min(character_count);
                if chunk_end <= offset {
                    return Err(BackendError::NonAdvancingTextRange {
                        node_id: encoded_id,
                        start,
                        end,
                    });
                }
                let text = dbus_operation(
                    self.operation_timeout,
                    "read bounded content chunk",
                    &encoded_id,
                    proxy.get_text(offset, chunk_end),
                )
                .await?;
                ranges.push(TextRangeRead {
                    start: offset,
                    end: chunk_end,
                    text,
                });
                offset = chunk_end;
                continue;
            }
            ranges.push(TextRangeRead { start, end, text });
            offset = end;
        }
        Ok((character_count, ranges))
    }

    async fn validate_content_object(
        &self,
        locator: &BackendLocator,
    ) -> Result<(String, ObjectRefOwned, atspi::InterfaceSet, Role), BackendError> {
        let encoded_id = locator.encode();
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let role = dbus_operation(
            self.operation_timeout,
            "validate content role",
            &encoded_id,
            proxy.get_role(),
        )
        .await?;
        if role == Role::PasswordText {
            return Err(BackendError::SecretContentDisabled(encoded_id));
        }
        let interfaces = dbus_operation(
            self.operation_timeout,
            "read content interfaces",
            &encoded_id,
            proxy.get_interfaces(),
        )
        .await?;
        drop(proxy);
        Ok((encoded_id, object, interfaces, role))
    }

    /// Deliver an atomic replacement request through AT-SPI EditableText.
    /// A true return value only confirms provider acceptance; callers must use
    /// authoritative Text readback before treating the semantic edit as done.
    pub async fn deliver_set_text_contents(
        &self,
        locator: &BackendLocator,
        new_text: &str,
    ) -> Result<(), BackendError> {
        let (encoded_id, object) = self.validate_plain_editable_target(locator).await?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create interface proxies for text update",
            &encoded_id,
            proxy.proxies(),
        )
        .await?;
        // Some accessibility providers accept EditableText writes only after
        // the public Component focus has been granted. This is a semantic
        // focus request, not keyboard/mouse injection, and keeps the backend
        // authoritative for the subsequent text readback.
        if let Ok(component) = proxies.component().await {
            let _ = dbus_operation(
                self.operation_timeout,
                "focus editable text control",
                &encoded_id,
                component.grab_focus(),
            )
            .await;
        }
        let editable = atspi_operation(
            self.operation_timeout,
            "create EditableText proxy",
            &encoded_id,
            proxies.editable_text(),
        )
        .await?;
        let accepted = dbus_operation(
            self.operation_timeout,
            "replace editable text contents",
            &encoded_id,
            editable.set_text_contents(new_text),
        )
        .await?;
        if !accepted {
            return Err(BackendError::TextUpdateRejected(encoded_id));
        }
        Ok(())
    }

    /// Deliver a replacement using the other public EditableText primitives.
    /// This is useful for providers that advertise SetTextContents but do not
    /// apply it. As with SetTextContents, acceptance is not verification.
    pub async fn deliver_delete_and_insert_text(
        &self,
        locator: &BackendLocator,
        existing_characters: usize,
        new_text: &str,
    ) -> Result<(), BackendError> {
        let (encoded_id, object) = self.validate_plain_editable_target(locator).await?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create interface proxies for text replacement",
            &encoded_id,
            proxy.proxies(),
        )
        .await?;
        let editable = atspi_operation(
            self.operation_timeout,
            "create EditableText proxy",
            &encoded_id,
            proxies.editable_text(),
        )
        .await?;
        let existing_characters = i32::try_from(existing_characters)
            .map_err(|_| BackendError::TextEditUnsupported(encoded_id.clone()))?;
        if existing_characters > 0 {
            let accepted = dbus_operation(
                self.operation_timeout,
                "delete existing editable text",
                &encoded_id,
                editable.delete_text(0, existing_characters),
            )
            .await?;
            if !accepted {
                return Err(BackendError::TextUpdateRejected(encoded_id));
            }
        }
        if !new_text.is_empty() {
            let new_characters = i32::try_from(new_text.chars().count())
                .map_err(|_| BackendError::TextEditUnsupported(encoded_id.clone()))?;
            let accepted = dbus_operation(
                self.operation_timeout,
                "insert replacement editable text",
                &encoded_id,
                editable.insert_text(0, new_text, new_characters),
            )
            .await?;
            if !accepted {
                return Err(BackendError::TextUpdateRejected(encoded_id));
            }
        }
        Ok(())
    }

    /// Compatibility entry point for callers that require one verified
    /// SetTextContents attempt. New semantic edit orchestration lives in the
    /// actuation layer where alternate strategies can be selected safely.
    pub async fn set_text_contents(
        &self,
        locator: &BackendLocator,
        new_text: &str,
    ) -> Result<(), BackendError> {
        let encoded_id = locator.encode();
        self.deliver_set_text_contents(locator, new_text).await?;

        // A provider returning true only acknowledges the AT-SPI method call.
        // It does not establish that the application's authoritative value was
        // changed. Poll the same semantic target through the public Text
        // interface before allowing a later action such as Submit to proceed.
        let deadline = Instant::now() + TEXT_WRITE_VERIFICATION_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(BackendError::TextUpdateNotVerified(encoded_id));
            }
            let readback =
                tokio::time::timeout(remaining, self.read_authoritative_text(locator)).await;
            match readback {
                Ok(Ok(value)) if text_update_is_verified(new_text, &value) => return Ok(()),
                Ok(Ok(_)) => {}
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    return Err(BackendError::OperationTimeout {
                        operation: "verify text update",
                        node_id: encoded_id,
                        timeout_ms: TEXT_WRITE_VERIFICATION_TIMEOUT.as_millis(),
                    });
                }
            }
            tokio::time::sleep(TEXT_WRITE_VERIFICATION_POLL.min(remaining)).await;
        }
    }

    async fn validate_plain_editable_text(
        &self,
        locator: &BackendLocator,
    ) -> Result<(String, ObjectRefOwned), BackendError> {
        let (encoded_id, object) = self.validate_plain_editable_target(locator).await?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let interfaces = dbus_operation(
            self.operation_timeout,
            "validate readable editable text interface",
            &encoded_id,
            proxy.get_interfaces(),
        )
        .await?;
        if !interfaces.contains(Interface::Text) {
            return Err(BackendError::TextEditUnsupported(encoded_id));
        }
        drop(proxy);
        Ok((encoded_id, object))
    }

    async fn validate_plain_editable_target(
        &self,
        locator: &BackendLocator,
    ) -> Result<(String, ObjectRefOwned), BackendError> {
        let encoded_id = locator.encode();
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let role = dbus_operation(
            self.operation_timeout,
            "validate editable text role",
            &encoded_id,
            proxy.get_role(),
        )
        .await?;
        if role == Role::PasswordText {
            return Err(BackendError::PasswordEditDisabled(encoded_id));
        }
        let interfaces = dbus_operation(
            self.operation_timeout,
            "validate EditableText interfaces",
            &encoded_id,
            proxy.get_interfaces(),
        )
        .await?;
        let states = dbus_operation(
            self.operation_timeout,
            "validate editable state",
            &encoded_id,
            proxy.get_state(),
        )
        .await?;
        if !interfaces.contains(Interface::EditableText)
            || !states.contains(State::Editable)
            || states.contains(State::MultiLine)
        {
            return Err(BackendError::TextEditUnsupported(encoded_id));
        }
        drop(proxy);
        Ok((encoded_id, object))
    }

    async fn validate_plain_text_readback(
        &self,
        locator: &BackendLocator,
    ) -> Result<(String, ObjectRefOwned), BackendError> {
        let encoded_id = locator.encode();
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let role = dbus_operation(
            self.operation_timeout,
            "validate text readback role",
            &encoded_id,
            proxy.get_role(),
        )
        .await?;
        if role == Role::PasswordText {
            return Err(BackendError::SecretContentDisabled(encoded_id));
        }
        let interfaces = dbus_operation(
            self.operation_timeout,
            "validate text readback interface",
            &encoded_id,
            proxy.get_interfaces(),
        )
        .await?;
        if !interfaces.contains(Interface::Text) {
            return Err(BackendError::ContentTextUnsupported(encoded_id));
        }
        drop(proxy);
        Ok((encoded_id, object))
    }

    pub async fn refresh_subtree(
        &self,
        locator: &BackendLocator,
        options: InspectOptions,
    ) -> Result<SemanticNode, BackendError> {
        let object = object_ref_from_id(locator)?;
        let mut context = TraversalContext {
            options,
            visited: HashSet::new(),
            nodes: 0,
            runtime_ids: RuntimeIdAllocator::default(),
            timing: Default::default(),
        };
        self.build_node(object, 0, None, &mut context).await
    }

    /// Print a normalized, read-only event stream for one selected application.
    pub async fn watch_events(&self, application: &ApplicationRef) -> Result<(), BackendError> {
        self.watch_events_with_capacity(application, DEFAULT_EVENT_BUFFER_CAPACITY)
            .await
    }

    pub async fn watch_events_with_capacity(
        &self,
        application: &ApplicationRef,
        capacity: usize,
    ) -> Result<(), BackendError> {
        let mut events = self.subscribe_events(application, capacity).await?;
        let mut sequence = 0_u64;
        while let Some(delivery) = events.recv().await {
            match delivery {
                EventDelivery::Event(event) => {
                    sequence = sequence.saturating_add(1);
                    println!("EVENT #{sequence}\n{event}\n");
                }
                EventDelivery::ResyncRequired { dropped } => {
                    println!("EVENT OVERFLOW\ndropped={dropped}\nresync-required=true\n");
                }
            }
        }
        Ok(())
    }

    pub async fn subscribe_events(
        &self,
        application: &ApplicationRef,
        capacity: usize,
    ) -> Result<EventSubscription, BackendError> {
        if capacity == 0 {
            return Err(BackendError::SemanticCache(
                "event buffer capacity must be greater than zero".to_owned(),
            ));
        }
        self.connection
            .register_event::<ObjectEvents>()
            .await
            .map_err(BackendError::EventStream)?;
        self.connection
            .register_event::<WindowEvents>()
            .await
            .map_err(BackendError::EventStream)?;
        self.connection
            .register_event::<CacheEvents>()
            .await
            .map_err(BackendError::EventStream)?;

        let selected_bus = application.backend_locator.bus_name().to_owned();
        let application_locator = application.backend_locator.clone();
        let connection = self.connection.connection().clone();
        let (sender, receiver) = tokio::sync::mpsc::channel(capacity);
        let resync_required = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let notify = Arc::new(tokio::sync::Notify::new());
        let producer_resync = resync_required.clone();
        let producer_dropped = dropped.clone();
        let producer_notify = notify.clone();
        let statistics = Arc::new(EventQueueStatistics::default());
        let producer_statistics = statistics.clone();
        let producer = tokio::spawn(async move {
            let events = MessageStream::from(&connection);
            futures_lite::pin!(events);
            loop {
                // Receiver ownership ends on generation replacement. Waiting
                // for an event from an already-dead application leaks the old
                // connection/task indefinitely; close is an independent wakeup.
                let message = tokio::select! {
                    _ = sender.closed() => break,
                    message = events.next() => match message {
                        Some(message) => message,
                        None => break,
                    },
                };
                let message = match message {
                    Ok(message) => message,
                    Err(error) => {
                        warn!(%error, "skipping unreadable D-Bus message on AT-SPI event stream");
                        producer_statistics.receive(&sender);
                        if deliver_event(
                            &sender,
                            crate::events::NormalizedEvent::Unknown {
                                locator: application_locator.clone(),
                                interface: "event-stream".to_owned(),
                                member: error.to_string(),
                            },
                            &producer_resync,
                            &producer_dropped,
                            &producer_notify,
                        )
                        .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                };
                if message.message_type() != MessageType::Signal {
                    continue;
                }
                let header = message.header();
                let Some(message_sender) = header.sender() else {
                    continue;
                };
                if message_sender.as_str() != selected_bus {
                    continue;
                }

                let normalized = match Event::try_from(&message) {
                    Ok(event) => crate::events::NormalizedEvent::from_atspi(&event),
                    Err(error) => match normalize_legacy_property_event(&message) {
                        Some(event) => {
                            warn!(%error, "accepted legacy-compatible AT-SPI PropertyChange event body");
                            event
                        }
                        None => {
                            warn!(%error, "falling back for malformed or unsupported AT-SPI event");
                            let interface = header
                                .interface()
                                .map(|value| value.as_str().to_owned())
                                .unwrap_or_else(|| "<missing>".to_owned());
                            let member = header
                                .member()
                                .map(|value| value.as_str().to_owned())
                                .unwrap_or_else(|| "<missing>".to_owned());
                            let Some(path) = header.path() else {
                                continue;
                            };
                            crate::events::NormalizedEvent::Unknown {
                                locator: BackendLocator::new(
                                    message_sender.as_str(),
                                    path.as_str(),
                                ),
                                interface,
                                member,
                            }
                        }
                    },
                };
                producer_statistics.receive(&sender);
                if deliver_event(
                    &sender,
                    normalized,
                    &producer_resync,
                    &producer_dropped,
                    &producer_notify,
                )
                .is_err()
                {
                    break;
                }
            }
        });
        Ok(EventSubscription {
            statistics,
            receiver,
            resync_required,
            dropped,
            notify,
            producer: Some(producer),
        })
    }

    pub async fn actions(&self, encoded_id: &str) -> Result<Vec<SemanticAction>, BackendError> {
        let id = BackendLocator::decode(encoded_id)?;
        let object = object_ref_from_id(&id)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(id.encode(), error))?;
        let interfaces = dbus_operation(
            self.operation_timeout,
            "read interfaces",
            &id.encode(),
            proxy.get_interfaces(),
        )
        .await?;
        if !interfaces.contains(Interface::Action) {
            return Err(BackendError::ActionUnsupported(id.encode()));
        }
        let proxies = atspi_operation(
            self.operation_timeout,
            "create interface proxies",
            &id.encode(),
            proxy.proxies(),
        )
        .await?;
        let action_proxy = atspi_operation(
            self.operation_timeout,
            "create Action proxy",
            &id.encode(),
            proxies.action(),
        )
        .await?;
        let actions = dbus_operation(
            self.operation_timeout,
            "read actions",
            &id.encode(),
            read_public_actions(&action_proxy),
        )
        .await?;
        Ok(map_actions(actions))
    }

    pub async fn activate(&self, encoded_id: &str) -> Result<SemanticAction, BackendError> {
        let actions = self.actions(encoded_id).await?;
        let selected = select_convenience_action(encoded_id, &actions)?;
        self.do_action(encoded_id, selected.index).await?;
        Ok(selected)
    }

    pub async fn do_action_by_name(
        &self,
        encoded_id: &str,
        name: &str,
    ) -> Result<SemanticAction, BackendError> {
        let actions = self.actions(encoded_id).await?;
        let selected = select_action_by_name(encoded_id, &actions, name)?;
        self.do_action(encoded_id, selected.index).await?;
        Ok(selected)
    }

    pub async fn do_action(
        &self,
        encoded_id: &str,
        index: i32,
    ) -> Result<SemanticAction, BackendError> {
        let actions = self.actions(encoded_id).await?;
        let selected = actions
            .get(usize::try_from(index).unwrap_or(usize::MAX))
            .ok_or_else(|| BackendError::ActionNotFound {
                node_id: encoded_id.to_owned(),
                index,
                count: actions.len(),
            })?
            .clone();

        let id = BackendLocator::decode(encoded_id)?;
        let object = object_ref_from_id(&id)?;
        // A modal action can retain its dispatch frame. Keep observation on
        // a different public connection, even when the action already replied.
        let address = self
            .application_peer_addresses
            .lock()
            .expect("peer address cache")
            .get(id.bus_name())
            .cloned();
        let connection = if let Some(address) = address {
            dbus_operation(
                self.operation_timeout,
                "connect action peer",
                encoded_id,
                async {
                    zbus::connection::Builder::address(address.as_str())?
                        .p2p()
                        .build()
                        .await
                },
            )
            .await?
        } else {
            self.connection.connection().clone()
        };
        let proxy = object
            .as_accessible_proxy(&connection)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(id.encode(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create interface proxies",
            &id.encode(),
            proxy.proxies(),
        )
        .await?;
        let action_proxy = atspi_operation(
            self.operation_timeout,
            "create Action proxy",
            &id.encode(),
            proxies.action(),
        )
        .await?;
        let delivery_started = Instant::now();
        let accepted = dbus_operation(
            self.operation_timeout,
            "invoke action",
            &id.encode(),
            action_proxy.do_action(index),
        )
        .await?;
        tracing::debug!(target: "gui2tui::product", locator = %encoded_id, action_index = selected.index, accepted, delivery_ms = delivery_started.elapsed().as_secs_f64() * 1000.0, "public action delivery returned");
        if !accepted {
            return Err(BackendError::ActionRejected {
                node_id: id.encode(),
                index,
            });
        }
        Ok(selected)
    }

    /// Adjust a qualified bounded Value by one advertised increment and
    /// independently verify the resulting authoritative CurrentValue.
    pub async fn adjust_value(
        &self,
        locator: &BackendLocator,
        increase: bool,
    ) -> Result<ValueMutation, BackendError> {
        self.mutate_value(locator, increase, None).await
    }

    pub async fn set_value(
        &self,
        locator: &BackendLocator,
        expected: f64,
        requested: f64,
    ) -> Result<ValueMutation, BackendError> {
        self.mutate_value(locator, true, Some((expected, requested)))
            .await
    }

    pub async fn value_parameters(
        &self,
        locator: &BackendLocator,
    ) -> Result<(f64, f64, f64), BackendError> {
        let (current, minimum, maximum, _) = self.value_domain_parameters(locator).await?;
        Ok((current, minimum, maximum))
    }

    /// Complete public Value domain for a current observation, including step.
    pub async fn value_domain_parameters(
        &self,
        locator: &BackendLocator,
    ) -> Result<(f64, f64, f64, f64), BackendError> {
        let fresh = self.refresh_node(locator, false).await?;
        if !fresh.capabilities.contains(&SemanticCapability::Value) {
            return Err(BackendError::ValueUnsupported(locator.encode()));
        }
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(locator.encode(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create Value parameter proxies",
            &locator.encode(),
            proxy.proxies(),
        )
        .await?;
        let metadata = read_adjustable_value_metadata(
            self.operation_timeout,
            &locator.encode(),
            Some(&proxies),
        )
        .await
        .ok_or_else(|| BackendError::ValueUnavailable(locator.encode()))?;
        Ok((
            metadata.current,
            metadata.minimum,
            metadata.maximum,
            metadata.increment,
        ))
    }

    /// Read every current public Selection member; no mutation or guessed index.
    pub async fn read_public_selection(
        &self,
        locator: &BackendLocator,
        cancel: Option<&crate::modality::CancellationToken>,
    ) -> Result<Vec<BackendLocator>, BackendError> {
        let id = locator.encode();
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|e| BackendError::ObjectUnavailable(id.clone(), e))?;
        let role = dbus_operation(
            self.operation_timeout,
            "read Selection role",
            &id,
            proxy.get_role(),
        )
        .await?;
        if role == Role::PasswordText {
            return Err(BackendError::SecretContentDisabled(id));
        }
        let proxies = atspi_operation(
            self.operation_timeout,
            "create public Selection proxies",
            &id,
            proxy.proxies(),
        )
        .await?;
        let selection = atspi_operation(
            self.operation_timeout,
            "create public Selection proxy",
            &id,
            proxies.selection(),
        )
        .await?;
        let count = dbus_operation(
            self.operation_timeout,
            "read public selected count",
            &id,
            selection.n_selected_children(),
        )
        .await?;
        if count < 0 {
            return Err(BackendError::SelectionReadbackAmbiguous(id));
        }
        let mut members = Vec::new();
        for index in 0..count {
            if cancel.is_some_and(|token| token.is_cancelled()) {
                return Err(BackendError::SemanticCache(
                    "Selection read cancelled".into(),
                ));
            }
            let member = dbus_operation(
                self.operation_timeout,
                "read public selected member",
                &id,
                selection.get_selected_child(index),
            )
            .await?;
            let member = node_id_from_ref(&member)
                .ok_or_else(|| BackendError::SelectionReadbackAmbiguous(id.clone()))?;
            if members.contains(&member) {
                return Err(BackendError::SelectionReadbackAmbiguous(id));
            }
            members.push(member);
        }
        Ok(members)
    }

    /// Read public Value facts without granting a mutation capability.
    pub async fn read_public_value_domain(
        &self,
        locator: &BackendLocator,
    ) -> Result<(f64, f64, f64, f64), BackendError> {
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|e| BackendError::ObjectUnavailable(locator.encode(), e))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create public Value proxies",
            &locator.encode(),
            proxy.proxies(),
        )
        .await?;
        let value = atspi_operation(
            self.operation_timeout,
            "create public Value proxy",
            &locator.encode(),
            proxies.value(),
        )
        .await?;
        let current = dbus_operation(
            self.operation_timeout,
            "read public Value current",
            &locator.encode(),
            value.current_value(),
        )
        .await?;
        let minimum = dbus_operation(
            self.operation_timeout,
            "read public Value minimum",
            &locator.encode(),
            value.minimum_value(),
        )
        .await?;
        let maximum = dbus_operation(
            self.operation_timeout,
            "read public Value maximum",
            &locator.encode(),
            value.maximum_value(),
        )
        .await?;
        let increment = dbus_operation(
            self.operation_timeout,
            "read public Value increment",
            &locator.encode(),
            value.minimum_increment(),
        )
        .await?;
        Ok((current, minimum, maximum, increment))
    }

    async fn mutate_value(
        &self,
        locator: &BackendLocator,
        increase: bool,
        exact: Option<(f64, f64)>,
    ) -> Result<ValueMutation, BackendError> {
        let encoded_id = locator.encode();
        let object = object_ref_from_id(locator)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let role = dbus_operation(
            self.operation_timeout,
            "read Value role",
            &encoded_id,
            proxy.get_role(),
        )
        .await?;
        if matches!(role, Role::ProgressBar | Role::LevelBar) {
            return Err(BackendError::ValueUnsupported(encoded_id));
        }
        let interfaces = dbus_operation(
            self.operation_timeout,
            "read interfaces for Value",
            &encoded_id,
            proxy.get_interfaces(),
        )
        .await?;
        let states = dbus_operation(
            self.operation_timeout,
            "read states for Value",
            &encoded_id,
            proxy.get_state(),
        )
        .await?;
        if !interfaces.contains(Interface::Value)
            || !states.contains(State::Enabled)
            || states.contains(State::ReadOnly)
        {
            return Err(BackendError::ValueUnsupported(encoded_id));
        }
        let proxies = atspi_operation(
            self.operation_timeout,
            "create interface proxies for Value",
            &locator.encode(),
            proxy.proxies(),
        )
        .await?;
        let value = atspi_operation(
            self.operation_timeout,
            "create Value proxy",
            &locator.encode(),
            proxies.value(),
        )
        .await?;
        let current = dbus_operation(
            self.operation_timeout,
            "read current Value",
            &locator.encode(),
            value.current_value(),
        )
        .await?;
        let minimum = dbus_operation(
            self.operation_timeout,
            "read minimum Value",
            &locator.encode(),
            value.minimum_value(),
        )
        .await?;
        let maximum = dbus_operation(
            self.operation_timeout,
            "read maximum Value",
            &locator.encode(),
            value.maximum_value(),
        )
        .await?;
        let increment = dbus_operation(
            self.operation_timeout,
            "read Value increment",
            &locator.encode(),
            value.minimum_increment(),
        )
        .await?;
        let metadata = ValueMetadata {
            current,
            minimum,
            maximum,
            increment,
        };
        if !metadata.is_usable() {
            return Err(BackendError::ValueUnavailable(encoded_id));
        }
        if exact.is_some_and(|(expected, _)| expected != current) {
            return Err(BackendError::ValueConflict(encoded_id));
        }
        let requested = if let Some((_, requested)) = exact {
            requested
        } else if increase {
            current + increment
        } else {
            current - increment
        };
        if !requested.is_finite() || requested < minimum || requested > maximum {
            return Ok(ValueMutation {
                previous: current,
                requested,
                resulting: current,
                normalized: false,
            });
        }
        dbus_operation(
            self.operation_timeout,
            "set current Value",
            &locator.encode(),
            value.set_current_value(requested),
        )
        .await?;
        // A successful property write may precede public value publication.
        // Poll readback only; never repeat the mutation to obtain confirmation.
        let deadline = Instant::now() + TEXT_WRITE_VERIFICATION_TIMEOUT;
        let resulting = loop {
            let observed = dbus_operation(
                self.operation_timeout,
                "verify current Value",
                &encoded_id,
                value.current_value(),
            )
            .await?;
            if !observed.is_finite() || observed < minimum || observed > maximum {
                return Err(BackendError::ValueUnavailable(encoded_id));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if observed == requested || remaining.is_zero() {
                break observed;
            }
            tokio::time::sleep(TEXT_WRITE_VERIFICATION_POLL.min(remaining)).await;
        };
        if !resulting.is_finite() || resulting < minimum || resulting > maximum {
            return Err(BackendError::ValueUnavailable(encoded_id));
        }
        Ok(ValueMutation {
            previous: current,
            requested,
            resulting,
            normalized: (resulting - requested).abs() > f64::EPSILON
                && (resulting - current).abs() > f64::EPSILON,
        })
    }

    /// Select a direct accessible child through its parent's Selection interface.
    /// Change membership using a fresh direct-child address, including multiselect lists.
    /// Single-selection public TableCell targets use the exact Table row API:
    /// a table's Accessible child list may also contain column headers, whose
    /// offsets are not necessarily Selection child addresses.
    pub async fn set_child_selected(
        &self,
        parent: &BackendLocator,
        child: &BackendLocator,
        selected: bool,
    ) -> Result<SelectionMembershipOutcome, BackendError> {
        let object = object_ref_from_id(parent)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|e| BackendError::ObjectUnavailable(parent.encode(), e))?;
        let children = dbus_operation(
            self.operation_timeout,
            "read selection children",
            &parent.encode(),
            proxy.get_children(),
        )
        .await?;
        let positions: Vec<_> = children
            .iter()
            .enumerate()
            .filter(|(_, c)| node_id_from_ref(c).as_ref() == Some(child))
            .map(|(i, _)| i)
            .collect();
        let [index] = positions.as_slice() else {
            return Err(BackendError::SelectionTargetNotCurrent {
                container_id: parent.encode(),
                target_id: child.encode(),
            });
        };
        {
            let interfaces = dbus_operation(
                self.operation_timeout,
                "read current selection owner interfaces",
                &parent.encode(),
                proxy.get_interfaces(),
            )
            .await?;
            if interfaces.contains(Interface::Selection) && interfaces.contains(Interface::Table) {
                let states = dbus_operation(
                    self.operation_timeout,
                    "read current selection owner states",
                    &parent.encode(),
                    proxy.get_state(),
                )
                .await?;
                if !states.contains(State::ReadOnly) {
                    let child_object = object_ref_from_id(child)?;
                    let child_proxy = self
                        .accessible_proxy(&child_object)
                        .await
                        .map_err(|e| BackendError::ObjectUnavailable(child.encode(), e))?;
                    let child_interfaces = dbus_operation(
                        self.operation_timeout,
                        "read current selection target interfaces",
                        &child.encode(),
                        child_proxy.get_interfaces(),
                    )
                    .await?;
                    let child_role = dbus_operation(
                        self.operation_timeout,
                        "read current selection target role",
                        &child.encode(),
                        child_proxy.get_role(),
                    )
                    .await?;
                    if child_interfaces.contains(Interface::TableCell)
                        && SemanticRole::from(child_role) == SemanticRole::Cell
                    {
                        // Choose this strategy before dispatch, never after an
                        // unknown/rejected Selection write. The helper derives
                        // the row from the exact live TableCell owner/position
                        // and verifies get_accessible_at returns that locator.
                        return self
                            .set_current_table_row_selected(
                                parent,
                                child,
                                selected,
                                states.contains(State::Multiselectable),
                                &children,
                            )
                            .await
                            .map(|()| SelectionMembershipOutcome::AcceptedAndConfirmed);
                    }
                }
            }
        }
        let child_index =
            i32::try_from(*index).map_err(|_| BackendError::SelectionIndexOutOfRange {
                node_id: parent.encode(),
                index: *index,
            })?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "selection interfaces",
            &parent.encode(),
            proxy.proxies(),
        )
        .await?;
        let selection = atspi_operation(
            self.operation_timeout,
            "Selection interface",
            &parent.encode(),
            proxies.selection(),
        )
        .await?;
        // Do not ask a provider to deselect an already-unselected child (or
        // reselect an already-selected one). Prove both exact membership and
        // the requested state afresh; a snapshot flag alone is insufficient.
        if let Ok(actual) = dbus_operation(
            self.operation_timeout,
            "read selection before setting",
            &parent.encode(),
            selection.is_child_selected(child_index),
        )
        .await
        {
            if actual == selected {
                let current_children = dbus_operation(
                    self.operation_timeout,
                    "verify already-satisfied selection members",
                    &parent.encode(),
                    proxy.get_children(),
                )
                .await?;
                if current_children != children {
                    return Err(BackendError::SelectionReadbackAmbiguous(parent.encode()));
                }
                if let Ok(confirmed) = dbus_operation(
                    self.operation_timeout,
                    "confirm already-satisfied selection state",
                    &parent.encode(),
                    selection.is_child_selected(child_index),
                )
                .await
                {
                    if confirmed == selected {
                        return Ok(SelectionMembershipOutcome::AlreadySatisfied);
                    }
                }
            }
        }
        let accepted = dbus_operation(
            self.operation_timeout,
            "change selection membership",
            &parent.encode(),
            async {
                if selected {
                    selection.select_child(child_index).await
                } else {
                    selection.deselect_child(child_index).await
                }
            },
        )
        .await?;
        if !accepted {
            return Err(BackendError::SelectionRejected {
                node_id: parent.encode(),
                index: *index,
            });
        }
        let deadline = Instant::now() + TEXT_WRITE_VERIFICATION_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(BackendError::SelectionReadbackAmbiguous(parent.encode()));
            }
            // Accepted delivery can precede the provider's selected-state update.
            // Poll public readback, while retaining exact child-list authority.
            let readback = tokio::time::timeout(remaining, async {
                let current_children = dbus_operation(
                    self.operation_timeout,
                    "refresh selection children",
                    &parent.encode(),
                    proxy.get_children(),
                )
                .await?;
                if current_children != children {
                    return Err(BackendError::SelectionReadbackAmbiguous(parent.encode()));
                }
                dbus_operation(
                    self.operation_timeout,
                    "read selected child",
                    &parent.encode(),
                    selection.is_child_selected(child_index),
                )
                .await
            })
            .await;
            match readback {
                Ok(Ok(actual)) if actual == selected => {
                    return Ok(SelectionMembershipOutcome::AcceptedAndConfirmed);
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(BackendError::SelectionReadbackAmbiguous(parent.encode())),
            }
            tokio::time::sleep(TEXT_WRITE_VERIFICATION_POLL.min(remaining)).await;
        }
    }

    pub async fn select_child(
        &self,
        parent: &BackendLocator,
        child_index: usize,
    ) -> Result<(), BackendError> {
        let encoded_id = parent.encode();
        let index =
            i32::try_from(child_index).map_err(|_| BackendError::SelectionIndexOutOfRange {
                node_id: encoded_id.clone(),
                index: child_index,
            })?;
        let object = object_ref_from_id(parent)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
        let interfaces = dbus_operation(
            self.operation_timeout,
            "read interfaces for selection",
            &encoded_id,
            proxy.get_interfaces(),
        )
        .await?;
        if !interfaces.contains(Interface::Selection) {
            return Err(BackendError::SelectionUnsupported(encoded_id));
        }
        let proxies = atspi_operation(
            self.operation_timeout,
            "create interface proxies for selection",
            &encoded_id,
            proxy.proxies(),
        )
        .await?;
        let selection = atspi_operation(
            self.operation_timeout,
            "create Selection proxy",
            &encoded_id,
            proxies.selection(),
        )
        .await?;
        let accepted = dbus_operation(
            self.operation_timeout,
            "select child",
            &encoded_id,
            selection.select_child(index),
        )
        .await?;
        if !accepted {
            return Err(BackendError::SelectionRejected {
                node_id: encoded_id,
                index: child_index,
            });
        }
        Ok(())
    }

    /// Select one exact current direct member. The target locator is semantic
    /// authority; the child index is derived from a fresh child list and is
    /// never accepted from a scene or command binding.
    pub async fn select_current_item(
        &self,
        collection: &BackendLocator,
        target: &BackendLocator,
        expected_role: &SemanticRole,
        action_name: Option<&str>,
    ) -> Result<SelectionMutation, BackendError> {
        let snapshot = self
            .current_selection_target(collection, target, expected_role)
            .await?;
        if snapshot.selected {
            return Ok(SelectionMutation {
                address: CurrentSelectionAddress::DirectChild(snapshot.index),
                already_selected: true,
            });
        }

        if let Some(action_name) = action_name {
            self.do_action_by_name(&target.encode(), action_name)
                .await?;
        } else {
            let collection_id = collection.encode();
            if !snapshot.interfaces.contains(Interface::Selection) {
                return Err(BackendError::SelectionUnsupported(collection_id));
            }
            let index = i32::try_from(snapshot.index).map_err(|_| {
                BackendError::SelectionIndexOutOfRange {
                    node_id: collection_id.clone(),
                    index: snapshot.index,
                }
            })?;
            let object = object_ref_from_id(collection)?;
            let proxy = self
                .accessible_proxy(&object)
                .await
                .map_err(|error| BackendError::ObjectUnavailable(collection_id.clone(), error))?;
            let proxies = atspi_operation(
                self.operation_timeout,
                "create interface proxies for current selection",
                &collection_id,
                proxy.proxies(),
            )
            .await?;
            let selection = atspi_operation(
                self.operation_timeout,
                "create Selection proxy for current target",
                &collection_id,
                proxies.selection(),
            )
            .await?;
            let accepted = dbus_operation(
                self.operation_timeout,
                "select exact current child",
                &collection_id,
                selection.select_child(index),
            )
            .await?;
            if !accepted {
                return Err(BackendError::SelectionRejected {
                    node_id: collection_id,
                    index: snapshot.index,
                });
            }
        }

        Ok(SelectionMutation {
            address: CurrentSelectionAddress::DirectChild(snapshot.index),
            already_selected: false,
        })
    }

    /// Freshly prove that one exact current direct member is selected.
    pub async fn current_item_is_selected(
        &self,
        collection: &BackendLocator,
        target: &BackendLocator,
        expected_role: &SemanticRole,
        action_selection: bool,
    ) -> Result<bool, BackendError> {
        let snapshot = self
            .current_selection_target(collection, target, expected_role)
            .await?;
        if !snapshot.selected {
            return Ok(false);
        }
        if action_selection && !snapshot.interfaces.contains(Interface::Selection) {
            return Ok(true);
        }
        if !snapshot.interfaces.contains(Interface::Selection) {
            return Err(BackendError::SelectionUnsupported(collection.encode()));
        }

        let collection_id = collection.encode();
        let object = object_ref_from_id(collection)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(collection_id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create Selection readback proxies",
            &collection_id,
            proxy.proxies(),
        )
        .await?;
        let selection = atspi_operation(
            self.operation_timeout,
            "create Selection readback proxy",
            &collection_id,
            proxies.selection(),
        )
        .await?;
        let count = dbus_operation(
            self.operation_timeout,
            "read selected-child count",
            &collection_id,
            selection.n_selected_children(),
        )
        .await?;
        if count > 1 {
            return Err(BackendError::SelectionReadbackAmbiguous(collection_id));
        }
        if count != 1 {
            return Ok(false);
        }
        let selected = dbus_operation(
            self.operation_timeout,
            "read exact selected child",
            &collection_id,
            selection.get_selected_child(0),
        )
        .await?;
        Ok(selected_object_matches(target, node_id_from_ref(&selected)))
    }

    /// Switch to one exact current PageTab. Selection-based implementations
    /// use the same fresh locator-to-index resolution as collection Select;
    /// action-based implementations still require a fresh target-specific
    /// current-page proof before returning success.
    pub async fn switch_current_page(
        &self,
        tab_list: &BackendLocator,
        target: &BackendLocator,
        action_name: Option<&str>,
    ) -> Result<SelectionMutation, BackendError> {
        let snapshot = self
            .current_page_target(tab_list, target, action_name.is_some())
            .await?;
        if snapshot.current {
            return Ok(SelectionMutation {
                address: CurrentSelectionAddress::DirectChild(snapshot.index),
                already_selected: true,
            });
        }
        if let Some(action_name) = action_name {
            self.do_action_by_name(&target.encode(), action_name)
                .await?;
            Ok(SelectionMutation {
                address: CurrentSelectionAddress::DirectChild(snapshot.index),
                already_selected: false,
            })
        } else {
            self.select_current_item(tab_list, target, &SemanticRole::Tab, None)
                .await
        }
    }

    /// Freshly prove that an exact current PageTab is the current page.
    pub async fn current_page_tab_is_current(
        &self,
        tab_list: &BackendLocator,
        target: &BackendLocator,
        action_selection: bool,
    ) -> Result<bool, BackendError> {
        Ok(self
            .current_page_target(tab_list, target, action_selection)
            .await?
            .current)
    }

    async fn current_page_target(
        &self,
        tab_list: &BackendLocator,
        target: &BackendLocator,
        action_selection: bool,
    ) -> Result<CurrentPageTarget, BackendError> {
        let selection_target = self
            .current_selection_target(tab_list, target, &SemanticRole::Tab)
            .await?;
        let tab_list_id = tab_list.encode();
        let target_id = target.encode();
        let tab_list_object = object_ref_from_id(tab_list)?;
        let tab_list_proxy = tab_list_object
            .as_accessible_proxy(self.connection.connection())
            .await
            .map_err(|error| BackendError::ObjectUnavailable(tab_list_id.clone(), error))?;
        let role = dbus_operation(
            self.operation_timeout,
            "read current PageTabList role",
            &tab_list_id,
            tab_list_proxy.get_role(),
        )
        .await?;
        if SemanticRole::from(role) != SemanticRole::TabList {
            return Err(BackendError::PageSwitchUnsupported(tab_list_id));
        }

        if selection_target.interfaces.contains(Interface::Selection) {
            let current = self
                .current_item_is_selected(tab_list, target, &SemanticRole::Tab, false)
                .await?;
            return Ok(CurrentPageTarget {
                index: selection_target.index,
                current,
            });
        }
        if !action_selection {
            return Err(BackendError::PageSwitchUnsupported(tab_list_id));
        }

        let target_object = object_ref_from_id(target)?;
        let target_proxy = target_object
            .as_accessible_proxy(self.connection.connection())
            .await
            .map_err(|error| BackendError::ObjectUnavailable(target_id.clone(), error))?;
        let target_states = dbus_operation(
            self.operation_timeout,
            "read current PageTab states",
            &target_id,
            target_proxy.get_state(),
        )
        .await?;
        if target_states.contains(State::Selected) {
            return Ok(CurrentPageTarget {
                index: selection_target.index,
                current: true,
            });
        }

        // Some public AT-SPI PageTab implementations expose the current page
        // through a composite PageTabList contract: the exact current target
        // is focused and the list's current-page label equals one unique
        // current child label. Neither focus nor a name is accepted alone,
        // and this evidence never identifies or rebinds a target locator.
        let target_name = dbus_operation(
            self.operation_timeout,
            "read current PageTab name",
            &target_id,
            target_proxy.name(),
        )
        .await?;
        let current_page_name = dbus_operation(
            self.operation_timeout,
            "read PageTabList current-page name",
            &tab_list_id,
            tab_list_proxy.name(),
        )
        .await?;
        if target_name.trim().is_empty() || current_page_name != target_name {
            return Ok(CurrentPageTarget {
                index: selection_target.index,
                current: false,
            });
        }
        let children = dbus_operation(
            self.operation_timeout,
            "read current PageTabList children for current-page proof",
            &tab_list_id,
            tab_list_proxy.get_children(),
        )
        .await?;
        let mut matching_names = 0_usize;
        for child in children {
            let Some(child_locator) = node_id_from_ref(&child) else {
                continue;
            };
            let child_id = child_locator.encode();
            let child_proxy = child
                .as_accessible_proxy(self.connection.connection())
                .await
                .map_err(|error| BackendError::ObjectUnavailable(child_id.clone(), error))?;
            let child_name = dbus_operation(
                self.operation_timeout,
                "read PageTab child name for uniqueness",
                &child_id,
                child_proxy.name(),
            )
            .await?;
            if child_name == target_name {
                matching_names = matching_names.saturating_add(1);
            }
        }
        if matching_names != 1 {
            return Err(BackendError::PageSwitchReadbackAmbiguous(tab_list_id));
        }
        Ok(CurrentPageTarget {
            index: selection_target.index,
            current: target_states.contains(State::Focused),
        })
    }

    /// Select the Table row containing one exact current realized cell. The
    /// row number is freshly derived from public Table structure.
    pub async fn select_current_table_row(
        &self,
        table: &BackendLocator,
        target_cell: &BackendLocator,
    ) -> Result<SelectionMutation, BackendError> {
        self.select_current_table_row_with_policy(table, target_cell, true)
            .await
    }

    async fn select_current_table_row_with_policy(
        &self,
        table: &BackendLocator,
        target_cell: &BackendLocator,
        skip_already_selected: bool,
    ) -> Result<SelectionMutation, BackendError> {
        let row = self.current_table_row(table, target_cell).await?;
        let selected = self.selected_table_rows(table).await?;
        if selected.len() > 1 {
            return Err(BackendError::SelectionReadbackAmbiguous(table.encode()));
        }
        if skip_already_selected && selected.as_slice() == [row] {
            return Ok(SelectionMutation {
                address: CurrentSelectionAddress::TableRow(row),
                already_selected: true,
            });
        }

        self.write_current_table_row_selection(table, row, true)
            .await?;
        Ok(SelectionMutation {
            address: CurrentSelectionAddress::TableRow(row),
            already_selected: false,
        })
    }

    // This changes membership, unlike the exclusive Human row selection.
    // Address only through current public TableCell evidence, and never retry
    // through Selection after this write (even if its outcome is unknown).
    async fn set_current_table_row_selected(
        &self,
        table: &BackendLocator,
        target_cell: &BackendLocator,
        selected: bool,
        multiple: bool,
        children: &[ObjectRefOwned],
    ) -> Result<(), BackendError> {
        let row = self
            .current_table_row_with_policy(table, target_cell, true)
            .await?;
        let mut expected = self.selected_table_rows(table).await?;
        if expected.iter().any(|row| *row < 0) {
            return Err(BackendError::SelectionReadbackAmbiguous(table.encode()));
        }
        expected.retain(|current| *current != row);
        if selected {
            expected.push(row);
        }
        expected.sort_unstable();
        expected.dedup();
        self.write_current_table_row_selection(table, row, selected)
            .await?;
        let object = object_ref_from_id(table)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(table.encode(), error))?;
        let deadline = Instant::now() + TEXT_WRITE_VERIFICATION_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(BackendError::SelectionReadbackAmbiguous(table.encode()));
            }
            let readback = tokio::time::timeout(remaining, async {
                let current_children = dbus_operation(
                    self.operation_timeout,
                    "refresh Table selection children",
                    &table.encode(),
                    proxy.get_children(),
                )
                .await?;
                if current_children != children
                    || self
                        .current_table_row_with_policy(table, target_cell, true)
                        .await?
                        != row
                {
                    return Err(BackendError::SelectionReadbackAmbiguous(table.encode()));
                }
                let mut actual = self.selected_table_rows(table).await?;
                actual.sort_unstable();
                // SelectChild/row membership can replace a single selection.
                // Absence of Multiselectable does not prove exclusivity: some
                // public tables omit that state while retaining multiple rows.
                // Deselect must preserve the other members in either case.
                Ok(actual == expected || (!multiple && selected && actual.as_slice() == [row]))
            })
            .await;
            match readback {
                Ok(Ok(true)) => return Ok(()),
                Ok(Ok(false)) => {}
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(BackendError::SelectionReadbackAmbiguous(table.encode())),
            }
            tokio::time::sleep(TEXT_WRITE_VERIFICATION_POLL.min(remaining)).await;
        }
    }

    async fn write_current_table_row_selection(
        &self,
        table: &BackendLocator,
        row: i32,
        selected: bool,
    ) -> Result<(), BackendError> {
        let table_id = table.encode();
        let object = object_ref_from_id(table)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(table_id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create Table selection proxies",
            &table_id,
            proxy.proxies(),
        )
        .await?;
        let table_proxy = atspi_operation(
            self.operation_timeout,
            "create Table selection proxy",
            &table_id,
            proxies.table(),
        )
        .await?;
        let accepted = dbus_operation(
            self.operation_timeout,
            "change exact current Table row membership",
            &table_id,
            async {
                if selected {
                    table_proxy.add_row_selection(row).await
                } else {
                    table_proxy.remove_row_selection(row).await
                }
            },
        )
        .await?;
        if !accepted {
            return Err(BackendError::SelectionRejected {
                node_id: table_id,
                index: usize::try_from(row).unwrap_or(usize::MAX),
            });
        }
        Ok(())
    }

    /// Freshly prove that the row containing the exact current cell is the
    /// sole selected row.
    pub async fn current_table_row_is_selected(
        &self,
        table: &BackendLocator,
        target_cell: &BackendLocator,
    ) -> Result<bool, BackendError> {
        let row = self.current_table_row(table, target_cell).await?;
        let selected = self.selected_table_rows(table).await?;
        if selected.len() > 1 {
            return Err(BackendError::SelectionReadbackAmbiguous(table.encode()));
        }
        Ok(selected_row_matches_target(
            target_cell,
            row,
            &selected,
            Some(target_cell.clone()),
        ))
    }

    /// Resolve one exact current TableCell to its public row/column position.
    /// The returned integers are presentation/backend addressing only; the
    /// exact cell locator remains the semantic identity.
    pub async fn current_table_cell_position(
        &self,
        table: &BackendLocator,
        target_cell: &BackendLocator,
    ) -> Result<(usize, usize), BackendError> {
        let (row, column) = self
            .revalidate_current_table_cell_position(table, target_cell)
            .await?;
        Ok((
            usize::try_from(row).map_err(|_| BackendError::TableRowTargetNotCurrent {
                table_id: table.encode(),
                target_id: target_cell.encode(),
            })?,
            usize::try_from(column).map_err(|_| BackendError::TableRowTargetNotCurrent {
                table_id: table.encode(),
                target_id: target_cell.encode(),
            })?,
        ))
    }

    /// Observation-only metadata. Reuses exact owner/reverse-locator proof;
    /// it does not authorize selection or change the operation execution path.
    pub async fn current_table_cell_structure(
        &self,
        table: &BackendLocator,
        target_cell: &BackendLocator,
    ) -> Result<(usize, usize, Option<usize>, Option<usize>), BackendError> {
        let (row, column) = self.current_table_cell_position(table, target_cell).await?;
        let proxy = TableCellProxy::builder(self.connection.connection())
            .destination(target_cell.bus_name())
            .and_then(|builder| builder.path(target_cell.object_path()))
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
        let span = dbus_operation(
            self.operation_timeout,
            "read observed TableCell span",
            &target_cell.encode(),
            proxy.inner().call_method("GetRowColumnSpan", &()),
        )
        .await
        .ok()
        .and_then(|reply| table_cell_span(&reply));
        let (row_span, column_span) = match span {
            Some((r, c, rs, cs)) if r as usize == row && c as usize == column => {
                (Some(rs as usize), Some(cs as usize))
            }
            Some(_) => {
                return Err(BackendError::TableRowTargetNotCurrent {
                    table_id: table.encode(),
                    target_id: target_cell.encode(),
                });
            }
            None => {
                let rs = dbus_operation(
                    self.operation_timeout,
                    "read observed TableCell row span",
                    &target_cell.encode(),
                    proxy.row_span(),
                )
                .await
                .ok()
                .filter(|v| *v > 0)
                .map(|v| v as usize);
                let cs = dbus_operation(
                    self.operation_timeout,
                    "read observed TableCell column span",
                    &target_cell.encode(),
                    proxy.column_span(),
                )
                .await
                .ok()
                .filter(|v| *v > 0)
                .map(|v| v as usize);
                (rs, cs)
            }
        };
        Ok((row, column, row_span, column_span))
    }

    async fn current_selection_target(
        &self,
        collection: &BackendLocator,
        target: &BackendLocator,
        expected_role: &SemanticRole,
    ) -> Result<CurrentSelectionTarget, BackendError> {
        let collection_id = collection.encode();
        let target_id = target.encode();
        let collection_object = object_ref_from_id(collection)?;
        let collection_proxy = collection_object
            .as_accessible_proxy(self.connection.connection())
            .await
            .map_err(|error| BackendError::ObjectUnavailable(collection_id.clone(), error))?;
        let collection_states = dbus_operation(
            self.operation_timeout,
            "read current collection states",
            &collection_id,
            collection_proxy.get_state(),
        )
        .await?;
        if collection_states.contains(State::Multiselectable) {
            return Err(BackendError::MultiSelectionUnsupported(collection_id));
        }
        if collection_states.contains(State::ReadOnly)
            || !current_item_states_are_available(&collection_states)
        {
            return Err(BackendError::SelectionTargetUnavailable(collection_id));
        }
        let interfaces = dbus_operation(
            self.operation_timeout,
            "read current collection interfaces",
            &collection_id,
            collection_proxy.get_interfaces(),
        )
        .await?;
        let children = dbus_operation(
            self.operation_timeout,
            "read current collection children",
            &collection_id,
            collection_proxy.get_children(),
        )
        .await?;
        let matches = children
            .iter()
            .enumerate()
            .filter_map(|(index, child)| {
                (node_id_from_ref(child).as_ref() == Some(target)).then_some(index)
            })
            .collect::<Vec<_>>();
        let [index] = matches.as_slice() else {
            return Err(BackendError::SelectionTargetNotCurrent {
                container_id: collection_id,
                target_id,
            });
        };

        let target_object = object_ref_from_id(target)?;
        let target_proxy = target_object
            .as_accessible_proxy(self.connection.connection())
            .await
            .map_err(|error| BackendError::ObjectUnavailable(target_id.clone(), error))?;
        let role = dbus_operation(
            self.operation_timeout,
            "read current selection target role",
            &target_id,
            target_proxy.get_role(),
        )
        .await?;
        if SemanticRole::from(role) != *expected_role {
            return Err(BackendError::SelectionTargetNotCurrent {
                container_id: collection.encode(),
                target_id,
            });
        }
        let states = dbus_operation(
            self.operation_timeout,
            "read current selection target states",
            &target_id,
            target_proxy.get_state(),
        )
        .await?;
        if states.contains(State::Multiselectable) {
            return Err(BackendError::MultiSelectionUnsupported(collection.encode()));
        }
        if !current_item_states_are_available(&states) {
            return Err(BackendError::SelectionTargetUnavailable(target_id));
        }
        Ok(CurrentSelectionTarget {
            index: *index,
            selected: states.contains(State::Selected),
            interfaces,
        })
    }

    async fn current_table_row(
        &self,
        table: &BackendLocator,
        target_cell: &BackendLocator,
    ) -> Result<i32, BackendError> {
        self.current_table_row_with_policy(table, target_cell, false)
            .await
    }

    async fn current_table_row_with_policy(
        &self,
        table: &BackendLocator,
        target_cell: &BackendLocator,
        allow_multiple: bool,
    ) -> Result<i32, BackendError> {
        let table_id = table.encode();
        let target_id = target_cell.encode();
        let table_object = object_ref_from_id(table)?;
        let table_accessible = table_object
            .as_accessible_proxy(self.connection.connection())
            .await
            .map_err(|error| BackendError::ObjectUnavailable(table_id.clone(), error))?;
        let interfaces = dbus_operation(
            self.operation_timeout,
            "read current Table interfaces",
            &table_id,
            table_accessible.get_interfaces(),
        )
        .await?;
        let states = dbus_operation(
            self.operation_timeout,
            "read current Table states",
            &table_id,
            table_accessible.get_state(),
        )
        .await?;
        if !interfaces.contains(Interface::Table)
            || (!allow_multiple && states.contains(State::Multiselectable))
            || states.contains(State::ReadOnly)
            || !current_item_states_are_available(&states)
        {
            return Err(BackendError::TableRowSelectionUnsupported(table_id));
        }
        let target_object = object_ref_from_id(target_cell)?;
        let target_accessible = target_object
            .as_accessible_proxy(self.connection.connection())
            .await
            .map_err(|error| BackendError::ObjectUnavailable(target_id.clone(), error))?;
        let target_role = dbus_operation(
            self.operation_timeout,
            "read current Table target role",
            &target_id,
            target_accessible.get_role(),
        )
        .await?;
        let target_interfaces = dbus_operation(
            self.operation_timeout,
            "read current Table target interfaces",
            &target_id,
            target_accessible.get_interfaces(),
        )
        .await?;
        let target_states = dbus_operation(
            self.operation_timeout,
            "read current Table target states",
            &target_id,
            target_accessible.get_state(),
        )
        .await?;
        if SemanticRole::from(target_role) != SemanticRole::Cell
            || !target_interfaces.contains(Interface::TableCell)
            || !current_item_states_are_available(&target_states)
        {
            return Err(BackendError::SelectionTargetUnavailable(target_id));
        }
        let (row, _) = self
            .revalidate_current_table_cell_position(table, target_cell)
            .await?;
        Ok(row)
    }

    async fn revalidate_current_table_cell_position(
        &self,
        table: &BackendLocator,
        target_cell: &BackendLocator,
    ) -> Result<(i32, i32), BackendError> {
        let table_id = table.encode();
        let target_id = target_cell.encode();
        let table_object = object_ref_from_id(table)?;
        let table_accessible = table_object
            .as_accessible_proxy(self.connection.connection())
            .await
            .map_err(|error| BackendError::ObjectUnavailable(table_id.clone(), error))?;
        let table_interfaces = dbus_operation(
            self.operation_timeout,
            "read current Table interfaces",
            &table_id,
            table_accessible.get_interfaces(),
        )
        .await?;
        if !table_interfaces.contains(Interface::Table) {
            return Err(BackendError::TableRowTargetNotCurrent {
                table_id,
                target_id,
            });
        }
        let target_object = object_ref_from_id(target_cell)?;
        let target_accessible = target_object
            .as_accessible_proxy(self.connection.connection())
            .await
            .map_err(|error| BackendError::ObjectUnavailable(target_id.clone(), error))?;
        let target_role = dbus_operation(
            self.operation_timeout,
            "read current Table target role",
            &target_id,
            target_accessible.get_role(),
        )
        .await?;
        let target_interfaces = dbus_operation(
            self.operation_timeout,
            "read current Table target interfaces",
            &target_id,
            target_accessible.get_interfaces(),
        )
        .await?;
        if SemanticRole::from(target_role) != SemanticRole::Cell
            || !target_interfaces.contains(Interface::TableCell)
        {
            return Err(BackendError::TableRowTargetNotCurrent {
                table_id,
                target_id,
            });
        }
        let table_cell = TableCellProxy::builder(self.connection.connection())
            .destination(target_cell.bus_name())
            .and_then(|builder| builder.path(target_cell.object_path()))
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .map_err(|error| BackendError::CacheBootstrap(error.to_string()))?;
        let current_table = dbus_operation(
            self.operation_timeout,
            "read current TableCell owner",
            &target_id,
            table_cell.table(),
        )
        .await?;
        if node_id_from_ref(&current_table).as_ref() != Some(table) {
            return Err(BackendError::TableRowTargetNotCurrent {
                table_id,
                target_id,
            });
        }
        let position = dbus_operation(
            self.operation_timeout,
            "read current TableCell position",
            &target_id,
            table_cell.position(),
        )
        .await;
        let (row, column) = match position {
            Ok(position) => position,
            Err(_) => {
                // Some public cells expose the method but cannot serve the
                // Position property. This is alternative read evidence before
                // any write, not a retry of an unknown selection operation.
                let reply = dbus_operation(
                    self.operation_timeout,
                    "read current TableCell row and column span",
                    &target_id,
                    table_cell.inner().call_method("GetRowColumnSpan", &()),
                )
                .await?;
                let Some(position) = table_cell_span_position(&reply) else {
                    return Err(BackendError::TableRowTargetNotCurrent {
                        table_id,
                        target_id,
                    });
                };
                position
            }
        };
        if row < 0 || column < 0 {
            return Err(BackendError::TableRowTargetNotCurrent {
                table_id,
                target_id,
            });
        }
        let proxies = atspi_operation(
            self.operation_timeout,
            "create current Table proxies",
            &table_id,
            table_accessible.proxies(),
        )
        .await?;
        let table_proxy = atspi_operation(
            self.operation_timeout,
            "create current Table proxy",
            &table_id,
            proxies.table(),
        )
        .await?;
        let resolved = dbus_operation(
            self.operation_timeout,
            "revalidate exact current Table cell",
            &table_id,
            table_proxy.get_accessible_at(row, column),
        )
        .await?;
        if node_id_from_ref(&resolved).as_ref() != Some(target_cell) {
            return Err(BackendError::TableRowTargetNotCurrent {
                table_id,
                target_id,
            });
        }
        Ok((row, column))
    }

    async fn selected_table_rows(&self, table: &BackendLocator) -> Result<Vec<i32>, BackendError> {
        let table_id = table.encode();
        let object = object_ref_from_id(table)?;
        let proxy = self
            .accessible_proxy(&object)
            .await
            .map_err(|error| BackendError::ObjectUnavailable(table_id.clone(), error))?;
        let proxies = atspi_operation(
            self.operation_timeout,
            "create Table readback proxies",
            &table_id,
            proxy.proxies(),
        )
        .await?;
        let table_proxy = atspi_operation(
            self.operation_timeout,
            "create Table readback proxy",
            &table_id,
            proxies.table(),
        )
        .await?;
        dbus_operation(
            self.operation_timeout,
            "read selected Table rows",
            &table_id,
            table_proxy.get_selected_rows(),
        )
        .await
    }

    /// Discover already-public managed members without instantiating every
    /// logical descendant. Cache membership is only a hint: parent and index
    /// are re-read from each exact public object before attaching it.
    async fn managed_child_refs(
        &self,
        parent: &BackendLocator,
        max_nodes: usize,
    ) -> (Vec<(Option<usize>, ObjectRefOwned)>, Vec<TreeTruncation>) {
        let mut candidates = Vec::new();
        let mut failures = Vec::new();
        match tokio::time::timeout(
            self.operation_timeout,
            fetch_cache(self.connection.connection(), parent.bus_name()),
        )
        .await
        {
            Ok(Ok(cache)) => candidates.extend(
                cache
                    .records
                    .into_iter()
                    .filter(|row| row.parent.as_ref() == Some(parent))
                    .map(|row| row.locator),
            ),
            _ => failures.push(TreeTruncation::ReadFailure {
                operation: "read managed member cache",
                node_id: parent.encode(),
            }),
        }
        let selection = async {
            let object = object_ref_from_id(parent)?;
            let proxy = self
                .accessible_proxy(&object)
                .await
                .map_err(|e| BackendError::ObjectUnavailable(parent.encode(), e))?;
            let interfaces = dbus_operation(
                self.operation_timeout,
                "read managed interfaces",
                &parent.encode(),
                proxy.get_interfaces(),
            )
            .await?;
            if !interfaces.contains(Interface::Selection) {
                return Ok::<_, BackendError>(false);
            }
            let proxies = atspi_operation(
                self.operation_timeout,
                "create managed proxies",
                &parent.encode(),
                proxy.proxies(),
            )
            .await?;
            let selection = atspi_operation(
                self.operation_timeout,
                "create managed Selection proxy",
                &parent.encode(),
                proxies.selection(),
            )
            .await?;
            let count = dbus_operation(
                self.operation_timeout,
                "read managed selected count",
                &parent.encode(),
                selection.n_selected_children(),
            )
            .await?;
            let count = usize::try_from(count).map_err(|_| {
                BackendError::SemanticCache("negative managed selected count".into())
            })?;
            for index in 0..count.min(max_nodes) {
                match dbus_operation(
                    self.operation_timeout,
                    "read managed selected member",
                    &parent.encode(),
                    selection.get_selected_child(index as i32),
                )
                .await
                {
                    Ok(object) => {
                        if let Some(locator) = node_id_from_ref(&object) {
                            candidates.push(locator);
                        }
                    }
                    Err(_) => {
                        failures.push(TreeTruncation::ReadFailure {
                            operation: "read managed selected member",
                            node_id: parent.encode(),
                        });
                        break;
                    }
                }
            }
            Ok(count > max_nodes)
        }
        .await;
        match selection {
            Ok(limited) => {
                if limited {
                    failures.push(TreeTruncation::MaxNodes { limit: max_nodes });
                }
            }
            Err(_) => failures.push(TreeTruncation::ReadFailure {
                operation: "read managed selection",
                node_id: parent.encode(),
            }),
        }
        let mut seen = HashSet::new();
        let mut children = Vec::new();
        for locator in candidates {
            if locator.bus_name() != parent.bus_name() || !seen.insert(locator.clone()) {
                continue;
            }
            let member = async {
                let object = object_ref_from_id(&locator)?;
                let proxy = self
                    .accessible_proxy(&object)
                    .await
                    .map_err(|e| BackendError::ObjectUnavailable(locator.encode(), e))?;
                let actual_parent = dbus_operation(
                    self.operation_timeout,
                    "verify managed parent",
                    &locator.encode(),
                    proxy.parent(),
                )
                .await?;
                if node_id_from_ref(&actual_parent).as_ref() != Some(parent) {
                    return Ok::<_, BackendError>(None);
                }
                let index = match dbus_operation(
                    self.operation_timeout,
                    "read managed member index",
                    &locator.encode(),
                    proxy.get_index_in_parent(),
                )
                .await
                {
                    Ok(index) => usize::try_from(index).ok(),
                    Err(_) => {
                        failures.push(TreeTruncation::ReadFailure {
                            operation: "read managed member index",
                            node_id: locator.encode(),
                        });
                        None
                    }
                };
                Ok(Some((index, object)))
            }
            .await;
            match member {
                Ok(Some(member)) => children.push(member),
                Ok(None) => failures.push(TreeTruncation::ReadFailure {
                    operation: "managed member parent changed",
                    node_id: locator.encode(),
                }),
                Err(_) => failures.push(TreeTruncation::ReadFailure {
                    operation: "read managed member",
                    node_id: locator.encode(),
                }),
            }
        }
        // Stable public order; a sparse subset never acquires invented indices.
        children.sort_by(|a, b| a.0.unwrap_or(usize::MAX).cmp(&b.0.unwrap_or(usize::MAX)));
        (children, failures)
    }

    /// Read public node facts without allocating a traversal identity or
    /// mutating traversal state. Workers never publish a semantic frame.
    async fn read_node_facts(
        &self,
        object: ObjectRefOwned,
        depth: usize,
        options: InspectOptions,
    ) -> (
        Result<NodeFacts, BackendError>,
        super::bootstrap::WalkMetrics,
    ) {
        let mut timing = super::bootstrap::WalkMetrics {
            metadata_nodes_read: 1,
            ..Default::default()
        };
        let result = async {
            let id = node_id_from_ref(&object).ok_or_else(|| {
                BackendError::ObjectUnavailable(
                    "<null>".into(),
                    atspi::AtspiError::NullRef("tree contains a null object reference"),
                )
            })?;
            let encoded_id = id.encode();
            let proxy_started = Instant::now();
            let proxy = self
                .accessible_proxy(&object)
                .await
                .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
            timing.proxy_discovery_ms += proxy_started.elapsed().as_secs_f64() * 1000.0;
            // These public metadata reads are independent. Keep the walk's
            // deterministic child order, identity allocation and node/depth
            // accounting, while overlapping D-Bus round trips within a node.
            let (
                (role, role_t),
                (name, name_t),
                (description, description_t),
                (states, states_t),
                (interfaces, interfaces_t),
            ) = tokio::join!(
                timed_read(dbus_operation(
                    self.operation_timeout,
                    "read role",
                    &encoded_id,
                    proxy.get_role(),
                )),
                timed_read(dbus_operation(
                    self.operation_timeout,
                    "read name",
                    &encoded_id,
                    proxy.name(),
                )),
                timed_read(dbus_operation(
                    self.operation_timeout,
                    "read description",
                    &encoded_id,
                    proxy.description(),
                )),
                timed_read(dbus_operation(
                    self.operation_timeout,
                    "read states",
                    &encoded_id,
                    proxy.get_state(),
                )),
                timed_read(dbus_operation(
                    self.operation_timeout,
                    "read interfaces",
                    &encoded_id,
                    proxy.get_interfaces(),
                )),
            );
            let metadata_times = [role_t, name_t, description_t, states_t, interfaces_t];
            timing.metadata_requests += 5;
            timing.metadata_rpc_sum_ms += metadata_times
                .iter()
                .map(|d| d.as_secs_f64() * 1000.0)
                .sum::<f64>();
            timing.metadata_batch_wall_sum_ms +=
                metadata_times.iter().max().unwrap().as_secs_f64() * 1000.0;
            let mut truncations = Vec::new();
            // MANAGES_DESCENDANTS exposes a logical collection, not an eager
            // GetChildren contract (a spreadsheet may report billions of cells).
            // State must be known before choosing the public discovery method.
            let managed = states
                .as_ref()
                .is_ok_and(|s| s.contains(State::ManagesDescendants));
            let started = Instant::now();
            let child_refs = if depth >= options.max_depth {
                None
            } else if managed {
                let count = dbus_operation(
                    self.operation_timeout,
                    "read managed child count",
                    &encoded_id,
                    proxy.child_count(),
                )
                .await;
                if count.as_ref().is_ok_and(|count| {
                    usize::try_from(*count).is_ok_and(|count| count <= options.max_nodes)
                }) {
                    // Small managed documents still expose real paragraphs;
                    // preserve their complete public enumeration within the
                    // caller's existing traversal budget.
                    Some(
                        dbus_operation(
                            self.operation_timeout,
                            "read children",
                            &encoded_id,
                            proxy.get_children(),
                        )
                        .await
                        .map(|children| {
                            children
                                .into_iter()
                                .enumerate()
                                .map(|(index, child)| (Some(index), child))
                                .collect()
                        }),
                    )
                } else {
                    truncations.push(TreeTruncation::ManagedDescendants);
                    if count.is_err() {
                        truncations.push(TreeTruncation::ReadFailure {
                            operation: "read managed child count",
                            node_id: encoded_id.clone(),
                        });
                    }
                    let (children, failures) =
                        self.managed_child_refs(&id, options.max_nodes).await;
                    truncations.extend(failures);
                    Some(Ok(children))
                }
            } else if states.is_err() {
                // Unknown state cannot justify an unbounded logical enumeration.
                Some(Err(BackendError::SemanticCache(
                    "child discovery requires public state".into(),
                )))
            } else {
                Some(
                    dbus_operation(
                        self.operation_timeout,
                        "read children",
                        &encoded_id,
                        proxy.get_children(),
                    )
                    .await
                    .map(|children| {
                        children
                            .into_iter()
                            .enumerate()
                            .map(|(index, child)| (Some(index), child))
                            .collect()
                    }),
                )
            };
            if child_refs.is_some() {
                timing.children_requests += 1;
                timing.children_rpc_sum_ms += started.elapsed().as_secs_f64() * 1000.0;
            }
            let auxiliary_started = Instant::now();
            for (operation, failed) in [
                ("read name", name.is_err()),
                ("read description", description.is_err()),
                ("read states", states.is_err()),
                ("read interfaces", interfaces.is_err()),
            ] {
                if failed {
                    truncations.push(TreeTruncation::ReadFailure {
                        operation,
                        node_id: encoded_id.clone(),
                    });
                }
            }
            let role = role?;
            let name = name.map(nonempty).unwrap_or_else(|error| {
                warn!(node_id = %encoded_id, %error, "could not read AT-SPI name");
                None
            });
            let description = description.map(nonempty).unwrap_or_else(|error| {
                warn!(node_id = %encoded_id, %error, "could not read AT-SPI description");
                None
            });
            let states = states
                .map(|set| set.into_iter().map(SemanticState::from).collect())
                .unwrap_or_else(|error| {
                    warn!(node_id = %encoded_id, %error, "could not read AT-SPI states");
                    Vec::new()
                });
            let interfaces = interfaces.unwrap_or_else(|error| {
                warn!(node_id = %encoded_id, %error, "could not read AT-SPI interfaces");
                Default::default()
            });

            let proxies = atspi_operation(
                self.operation_timeout,
                "create interface proxies",
                &encoded_id,
                proxy.proxies(),
            )
            .await
            .map_err(|error| {
                warn!(node_id = %encoded_id, %error, "could not create interface proxies");
                truncations.push(TreeTruncation::ReadFailure {
                    operation: "create interface proxies",
                    node_id: encoded_id.clone(),
                });
                error
            })
            .ok();
            let actions = if interfaces.contains(Interface::Action) {
                if let Some(proxies) = &proxies {
                    match atspi_operation(
                        self.operation_timeout,
                        "create Action proxy",
                        &encoded_id,
                        proxies.action(),
                    )
                    .await
                    {
                        Ok(action_proxy) => dbus_operation(
                            self.operation_timeout,
                            "read actions",
                            &encoded_id,
                            read_public_actions(&action_proxy),
                        )
                        .await
                        .map(map_actions)
                        .unwrap_or_else(|error| {
                            warn!(node_id = %encoded_id, %error, "could not read AT-SPI actions");
                            truncations.push(TreeTruncation::ReadFailure {
                                operation: "read actions",
                                node_id: encoded_id.clone(),
                            });
                            Vec::new()
                        }),
                        Err(error) => {
                            warn!(node_id = %encoded_id, %error, "could not create Action proxy");
                            truncations.push(TreeTruncation::ReadFailure {
                                operation: "create Action proxy",
                                node_id: encoded_id.clone(),
                            });
                            Vec::new()
                        }
                    }
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };

            let value = read_value(
                self.operation_timeout,
                &encoded_id,
                role,
                interfaces,
                proxies.as_ref(),
            )
            .await
            .unwrap_or_else(|error| {
                warn!(node_id = %encoded_id, %error, "could not read AT-SPI value");
                truncations.push(TreeTruncation::ReadFailure {
                    operation: "read value",
                    node_id: encoded_id.clone(),
                });
                None
            });
            let adjustable_value = if interfaces.contains(Interface::Value)
                && states.contains(&SemanticState::Enabled)
                && !states.contains(&SemanticState::ReadOnly)
            {
                read_adjustable_value_metadata(
                    self.operation_timeout,
                    &encoded_id,
                    proxies.as_ref(),
                )
                .await
                .is_some()
            } else {
                false
            };
            let geometry = if options.verbose && interfaces.contains(Interface::Component) {
                read_geometry(self.operation_timeout, &encoded_id, &proxy).await
            } else {
                None
            };
            let debug = DebugInfo {
                atspi_role: role.name().to_owned(),
                bus_name: id.bus_name().to_owned(),
                object_path: id.object_path().to_owned(),
                interfaces: interfaces
                    .iter()
                    .map(|interface| format!("{interface:?}"))
                    .collect(),
                geometry,
            };

            timing.auxiliary_attributes_wall_sum_ms +=
                auxiliary_started.elapsed().as_secs_f64() * 1000.0;

            let child_count = if child_refs.is_none() {
                let started = Instant::now();
                let result = dbus_operation(
                    self.operation_timeout,
                    "read child count",
                    &encoded_id,
                    proxy.child_count(),
                )
                .await;
                timing.children_requests += 1;
                timing.children_rpc_sum_ms += started.elapsed().as_secs_f64() * 1000.0;
                Some(result)
            } else {
                None
            };
            let (semantic_role, text_input_kind) = semantic_role_and_input_kind(role, interfaces);
            let capabilities = semantic_capabilities(
                interfaces,
                &states,
                semantic_role.clone(),
                text_input_kind,
                role,
                adjustable_value,
            );

            let node = SemanticNode {
                runtime_id: RuntimeNodeId::new(0),
                backend_locator: id,
                index_in_parent: None,
                role: semantic_role,
                name,
                description,
                value,
                text_input_kind,
                states,
                actions,
                capabilities,
                children: Vec::new(),
                truncations,
                debug,
            };
            Ok(NodeFacts {
                node,
                child_refs,
                child_count,
            })
        }
        .await;
        (result, timing)
    }

    fn build_node<'a>(
        &'a self,
        object: ObjectRefOwned,
        depth: usize,
        index_in_parent: Option<usize>,
        context: &'a mut TraversalContext,
    ) -> Pin<Box<dyn Future<Output = Result<SemanticNode, BackendError>> + Send + 'a>> {
        self.build_prepared_node(object, depth, index_in_parent, None, context)
    }

    fn build_prepared_node<'a>(
        &'a self,
        object: ObjectRefOwned,
        depth: usize,
        index_in_parent: Option<usize>,
        prepared: Option<Result<NodeFacts, BackendError>>,
        context: &'a mut TraversalContext,
    ) -> Pin<Box<dyn Future<Output = Result<SemanticNode, BackendError>> + Send + 'a>> {
        Box::pin(async move {
            // Only this ordered owner allocates IDs and consumes node budget.
            context.nodes += 1;
            let runtime_id = context.runtime_ids.allocate();
            let id = node_id_from_ref(&object).ok_or_else(|| {
                BackendError::ObjectUnavailable(
                    "<null>".into(),
                    atspi::AtspiError::NullRef("tree contains a null object reference"),
                )
            })?;
            let encoded_id = id.encode();
            context.visited.insert(encoded_id.clone());
            let facts = match prepared {
                Some(facts) => facts?,
                None => {
                    context.timing.node_read_batches += 1;
                    context.timing.node_read_peak = context.timing.node_read_peak.max(1);
                    let (facts, timing) =
                        self.read_node_facts(object, depth, context.options).await;
                    context.timing.include_read(&timing);
                    facts?
                }
            };
            let NodeFacts {
                mut node,
                child_refs,
                child_count,
            } = facts;
            if node.backend_locator != id {
                return Err(BackendError::SemanticCache(
                    "prefetched node identity mismatch".into(),
                ));
            }
            node.runtime_id = runtime_id;
            node.index_in_parent = index_in_parent;
            if let Some(child_refs) = child_refs {
                match child_refs {
                    Ok(child_refs) => {
                        let mut pending = child_refs.into_iter().peekable();
                        while pending.peek().is_some() {
                            if context.nodes >= context.options.max_nodes {
                                if !node
                                    .truncations
                                    .iter()
                                    .any(|t| matches!(t, TreeTruncation::MaxNodes { .. }))
                                {
                                    node.truncations.push(TreeTruncation::MaxNodes {
                                        limit: context.options.max_nodes,
                                    });
                                }
                                break;
                            }
                            let capacity = self
                                .tree_read_concurrency
                                .min(context.options.max_nodes.saturating_sub(context.nodes));
                            let mut plans = Vec::new();
                            let mut batch_ids = HashSet::new();
                            while plans.len() < capacity {
                                let Some((index, child)) = pending.next() else {
                                    break;
                                };
                                let Some(child_id) = node_id_from_ref(&child) else {
                                    continue;
                                };
                                if context.visited.contains(&child_id.encode())
                                    || !batch_ids.insert(child_id.encode())
                                {
                                    warn!(node_id=%child_id,"skipping AT-SPI cycle or duplicate object");
                                    continue;
                                }
                                plans.push((index, child));
                            }
                            if plans.is_empty() {
                                continue;
                            }
                            if plans.len() == 1 {
                                let (index, child) = plans.pop().unwrap();
                                let result =
                                    self.build_node(child, depth + 1, index, context).await;
                                append_child_result(&mut node, result)?;
                                continue;
                            }
                            // Complete one bounded metadata batch before descending;
                            // recursive levels never multiply the in-flight bound.
                            context.timing.node_read_batches += 1;
                            context.timing.node_read_peak =
                                context.timing.node_read_peak.max(plans.len());
                            let mut reads = tokio::task::JoinSet::new();
                            let mut ordered: Vec<
                                Option<(
                                    Result<NodeFacts, BackendError>,
                                    super::bootstrap::WalkMetrics,
                                )>,
                            > = (0..plans.len()).map(|_| None).collect();
                            for (position, (_, child)) in plans.iter().enumerate() {
                                let backend = self.clone();
                                let child = child.clone();
                                let options = context.options;
                                reads.spawn(async move {
                                    (
                                        position,
                                        backend.read_node_facts(child, depth + 1, options).await,
                                    )
                                });
                            }
                            while let Some(read) = reads.join_next().await {
                                let (position, result) = read.map_err(|_| {
                                    BackendError::SemanticCache("AX metadata worker failed".into())
                                })?;
                                ordered[position] = Some(result);
                            }
                            for timing in ordered.iter().flatten().map(|(_, timing)| timing) {
                                context.timing.include_read(timing);
                            }
                            for ((index, child), read) in plans.into_iter().zip(ordered) {
                                if context.nodes >= context.options.max_nodes {
                                    // Remaining prepared results are discarded explicitly,
                                    // with no source or authority publication.
                                    context.timing.metadata_discarded += 1;
                                    if !node
                                        .truncations
                                        .iter()
                                        .any(|t| matches!(t, TreeTruncation::MaxNodes { .. }))
                                    {
                                        node.truncations.push(TreeTruncation::MaxNodes {
                                            limit: context.options.max_nodes,
                                        });
                                    }
                                    continue;
                                }
                                let child_id =
                                    node_id_from_ref(&child).expect("validated child reference");
                                if context.visited.contains(&child_id.encode()) {
                                    context.timing.metadata_discarded += 1;
                                    continue;
                                }
                                let (facts, _) = read.ok_or_else(|| {
                                    BackendError::SemanticCache("AX metadata result missing".into())
                                })?;
                                let result = self
                                    .build_prepared_node(
                                        child,
                                        depth + 1,
                                        index,
                                        Some(facts),
                                        context,
                                    )
                                    .await;
                                append_child_result(&mut node, result)?;
                            }
                        }
                    }
                    Err(error) => {
                        warn!(node_id=%encoded_id,%error,"could not read AT-SPI children");
                        node.truncations.push(TreeTruncation::ReadFailure {
                            operation: "read children",
                            node_id: encoded_id.clone(),
                        });
                    }
                }
            } else if let Some(child_count) = child_count {
                match child_count {
                    Ok(count) if count > 0 => node.truncations.push(TreeTruncation::MaxDepth {
                        limit: context.options.max_depth,
                    }),
                    Ok(_) => {}
                    Err(BackendError::OperationTimeout {
                        operation, node_id, ..
                    }) => node
                        .truncations
                        .push(TreeTruncation::OperationTimeout { operation, node_id }),
                    Err(error) => {
                        warn!(node_id=%encoded_id,%error,"could not determine max-depth truncation");
                        node.truncations.push(TreeTruncation::ReadFailure {
                            operation: "read child count",
                            node_id: encoded_id,
                        });
                    }
                }
            }
            Ok(node)
        })
    }
}

fn deliver_event(
    sender: &tokio::sync::mpsc::Sender<crate::events::NormalizedEvent>,
    event: crate::events::NormalizedEvent,
    resync_required: &AtomicBool,
    dropped: &AtomicU64,
    notify: &tokio::sync::Notify,
) -> Result<(), ()> {
    match sender.try_send(event) {
        Ok(()) => Ok(()),
        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
            dropped.fetch_add(1, Ordering::Relaxed);
            if !resync_required.swap(true, Ordering::AcqRel) {
                notify.notify_one();
            }
            Ok(())
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => Err(()),
    }
}

const ENRICHMENT_CONCURRENCY: usize = 32;

async fn enrich_records(
    connection: zbus::Connection,
    timeout: Duration,
    records: Vec<BulkAccessibleRecord>,
) -> (Vec<BulkAccessibleRecord>, usize) {
    let mut pending = records.into_iter();
    let mut tasks = tokio::task::JoinSet::new();
    let mut enriched = Vec::new();
    let mut rpc_count = 0;

    for _ in 0..ENRICHMENT_CONCURRENCY {
        let Some(record) = pending.next() else { break };
        let connection = connection.clone();
        tasks.spawn(enrich_record(connection, timeout, record));
    }
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok((record, calls)) => {
                enriched.push(record);
                rpc_count += calls;
            }
            Err(error) => warn!(%error, "selective cache enrichment task failed"),
        }
        if let Some(record) = pending.next() {
            let connection = connection.clone();
            tasks.spawn(enrich_record(connection, timeout, record));
        }
    }
    (enriched, rpc_count)
}

async fn enrich_record(
    connection: zbus::Connection,
    timeout: Duration,
    mut record: BulkAccessibleRecord,
) -> (BulkAccessibleRecord, usize) {
    let mut calls = 0;
    let node_id = record.locator.encode();
    let object = match object_ref_from_id(&record.locator) {
        Ok(object) => object,
        Err(_) => return (record, calls),
    };

    if record.name.is_none() && role_needs_name(record.role) {
        calls += 1;
        if let Ok(proxy) = object.as_accessible_proxy(&connection).await
            && let Ok(Ok(name)) = tokio::time::timeout(timeout, proxy.name()).await
        {
            record.name = nonempty(name);
        }
    }

    if record.interfaces.contains(Interface::Action) {
        calls += 1;
        if let Ok(proxy) = ActionProxy::builder(&connection)
            .destination(record.locator.bus_name())
            .and_then(|builder| builder.path(record.locator.object_path()))
            && let Ok(Ok(proxy)) = tokio::time::timeout(timeout, proxy.build()).await
            && let Ok(Ok(actions)) =
                tokio::time::timeout(timeout, read_public_actions(&proxy)).await
        {
            record.actions = map_actions(actions);
        }
    }

    if role_allows_text_value(record.role, record.interfaces)
        && record.interfaces.contains(Interface::Text)
        && let Ok(proxy) = TextProxy::builder(&connection)
            .destination(record.locator.bus_name())
            .and_then(|builder| builder.path(record.locator.object_path()))
        && let Ok(Ok(proxy)) = tokio::time::timeout(timeout, proxy.build()).await
    {
        calls += 1;
        if let Ok(Ok(total_count)) = tokio::time::timeout(timeout, proxy.character_count()).await {
            let count = total_count.clamp(0, 256);
            calls += 1;
            if let Ok(Ok(mut text)) = tokio::time::timeout(timeout, proxy.get_text(0, count)).await
            {
                if total_count > count {
                    text.push('…');
                }
                record.value = nonempty(text);
            }
        }
    }
    if record.interfaces.contains(Interface::Value)
        && record.states.contains(State::Enabled)
        && !record.states.contains(State::ReadOnly)
        && let Ok(proxy) = ValueProxy::builder(&connection)
            .destination(record.locator.bus_name())
            .and_then(|builder| builder.path(record.locator.object_path()))
        && let Ok(Ok(proxy)) = tokio::time::timeout(timeout, proxy.build()).await
    {
        calls += 4;
        let current = tokio::time::timeout(timeout, proxy.current_value()).await;
        let minimum = tokio::time::timeout(timeout, proxy.minimum_value()).await;
        let maximum = tokio::time::timeout(timeout, proxy.maximum_value()).await;
        let increment = tokio::time::timeout(timeout, proxy.minimum_increment()).await;
        if let (Ok(Ok(current)), Ok(Ok(minimum)), Ok(Ok(maximum)), Ok(Ok(increment))) =
            (current, minimum, maximum, increment)
        {
            let metadata = ValueMetadata {
                current,
                minimum,
                maximum,
                increment,
            };
            if metadata.is_usable() {
                record.value = Some(current.to_string());
                record.adjustable_value = true;
            }
        }
    }
    tracing::trace!(node_id, calls, "selectively enriched cache record");
    (record, calls)
}

fn role_needs_name(role: Role) -> bool {
    matches!(
        SemanticRole::from(role),
        SemanticRole::Application
            | SemanticRole::Window
            | SemanticRole::Dialog
            | SemanticRole::Label
            | SemanticRole::Button
            | SemanticRole::ToggleButton
            | SemanticRole::CheckBox
            | SemanticRole::RadioButton
            | SemanticRole::Text
            | SemanticRole::TextInput
            | SemanticRole::ComboBox
            | SemanticRole::Menu
            | SemanticRole::MenuItem
            | SemanticRole::List
            | SemanticRole::ListItem
            | SemanticRole::StatusBar
    )
}

fn semantic_node_count(node: &SemanticNode) -> usize {
    1 + node.children.iter().map(semantic_node_count).sum::<usize>()
}

fn repair_root_relationships(
    records: &mut [BulkAccessibleRecord],
    application: &BackendLocator,
    root_children: &[ObjectRefOwned],
) {
    let indices: std::collections::HashMap<_, _> = root_children
        .iter()
        .enumerate()
        .filter_map(|(index, child)| node_id_from_ref(child).map(|locator| (locator, index)))
        .collect();
    for record in records {
        if let Some(index) = indices.get(&record.locator) {
            record.parent = Some(application.clone());
            record.index_in_parent = Some(*index);
        }
    }
}

type IndexedChildReferences = Vec<(Option<usize>, ObjectRefOwned)>;

struct NodeFacts {
    node: SemanticNode,
    child_refs: Option<Result<IndexedChildReferences, BackendError>>,
    child_count: Option<Result<i32, BackendError>>,
}

fn append_child_result(
    parent: &mut SemanticNode,
    result: Result<SemanticNode, BackendError>,
) -> Result<(), BackendError> {
    match result {
        Ok(child) => parent.children.push(child),
        Err(BackendError::ObjectUnavailable(node_id, error)) => {
            warn!(%node_id,%error,"skipping stale AT-SPI child object");
            parent.truncations.push(TreeTruncation::ReadFailure {
                operation: "read child object",
                node_id,
            });
        }
        Err(BackendError::OperationTimeout {
            operation, node_id, ..
        }) => {
            warn!(%node_id,%operation,"skipping timed-out AT-SPI child object");
            parent
                .truncations
                .push(TreeTruncation::OperationTimeout { operation, node_id });
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

async fn timed_read<F: Future>(future: F) -> (F::Output, Duration) {
    let started = Instant::now();
    let output = future.await;
    (output, started.elapsed())
}

struct TraversalContext {
    timing: super::bootstrap::WalkMetrics,
    options: InspectOptions,
    visited: HashSet<String>,
    nodes: usize,
    runtime_ids: RuntimeIdAllocator,
}

struct CurrentSelectionTarget {
    index: usize,
    selected: bool,
    interfaces: InterfaceSet,
}

struct CurrentPageTarget {
    index: usize,
    current: bool,
}

fn current_item_states_are_available(states: &StateSet) -> bool {
    (states.contains(State::Enabled) || states.contains(State::Sensitive))
        && !states.contains(State::Defunct)
        && (states.contains(State::Showing) || states.contains(State::Visible))
}

fn selected_object_matches(expected: &BackendLocator, selected: Option<BackendLocator>) -> bool {
    selected.as_ref() == Some(expected)
}

fn selected_row_matches_target(
    expected: &BackendLocator,
    current_row: i32,
    selected_rows: &[i32],
    current_row_target: Option<BackendLocator>,
) -> bool {
    selected_rows == [current_row] && current_row_target.as_ref() == Some(expected)
}

fn table_cell_span_position(reply: &zbus::Message) -> Option<(i32, i32)> {
    table_cell_span(reply).map(|(row, column, _, _)| (row, column))
}

fn table_cell_span(reply: &zbus::Message) -> Option<(i32, i32, i32, i32)> {
    // The current public IDL includes a success boolean. Some deployed public
    // providers return only the four integers. Interpret the reply shape, not
    // application/toolkit identity, and still require reverse locator proof.
    let (row, column, row_span, column_span) =
        if let Ok((known, row, column, row_span, column_span)) =
            reply.body().deserialize::<(bool, i32, i32, i32, i32)>()
        {
            if !known {
                return None;
            }
            (row, column, row_span, column_span)
        } else {
            reply.body().deserialize::<(i32, i32, i32, i32)>().ok()?
        };
    (row >= 0 && column >= 0 && row_span > 0 && column_span > 0).then_some((
        row,
        column,
        row_span,
        column_span,
    ))
}

fn node_id_from_ref(object: &ObjectRefOwned) -> Option<BackendLocator> {
    Some(BackendLocator::new(
        object.name_as_str()?,
        object.path_as_str().to_owned(),
    ))
}

fn object_ref_from_id(id: &BackendLocator) -> Result<ObjectRefOwned, BackendError> {
    let (bus, path) = id
        .as_atspi()
        .ok_or(BackendError::UnsupportedDesktopOperation(
            "AT-SPI object lookup",
        ))?;
    let name = UniqueName::try_from(bus.to_owned())
        .map_err(|_| crate::semantic::BackendLocatorError::InvalidBusName(bus.to_owned()))?;
    let path = ObjectPath::try_from(path.to_owned())
        .map_err(|_| crate::semantic::BackendLocatorError::InvalidObjectPath(path.to_owned()))?;
    Ok(ObjectRef::new_owned(name, path))
}

async fn fetch_relation_set(
    connection: &zbus::Connection,
    timeout: Duration,
    locator: &BackendLocator,
) -> Result<Vec<BackendRelation>, BackendError> {
    let encoded_id = locator.encode();
    let object = object_ref_from_id(locator)?;
    let proxy = object
        .as_accessible_proxy(connection)
        .await
        .map_err(|error| BackendError::ObjectUnavailable(encoded_id.clone(), error))?;
    let relation_set = dbus_operation(
        timeout,
        "read accessible relation set",
        &encoded_id,
        proxy.get_relation_set(),
    )
    .await?;
    Ok(relation_set
        .into_iter()
        .map(|(kind, targets)| BackendRelation {
            kind: SemanticRelationKind::from(kind),
            targets: targets.iter().filter_map(node_id_from_ref).collect(),
        })
        .collect())
}

async fn dbus_operation<T, F>(
    timeout: Duration,
    operation: &'static str,
    node_id: &str,
    future: F,
) -> Result<T, BackendError>
where
    F: Future<Output = zbus::Result<T>>,
{
    tokio::time::timeout(timeout, future)
        .await
        .map_err(|_| timeout_error(timeout, operation, node_id))?
        .map_err(|error| map_dbus_error(node_id.to_owned(), error))
}

async fn atspi_operation<T, F>(
    timeout: Duration,
    operation: &'static str,
    node_id: &str,
    future: F,
) -> Result<T, BackendError>
where
    F: Future<Output = Result<T, atspi::AtspiError>>,
{
    tokio::time::timeout(timeout, future)
        .await
        .map_err(|_| timeout_error(timeout, operation, node_id))?
        .map_err(|source| BackendError::DbusCall {
            node_id: node_id.to_owned(),
            source,
        })
}

fn timeout_error(
    timeout: Duration,
    operation: &'static str,
    node_id: impl Into<String>,
) -> BackendError {
    BackendError::OperationTimeout {
        operation,
        node_id: node_id.into(),
        timeout_ms: timeout.as_millis(),
    }
}

fn map_dbus_error(node_id: String, error: zbus::Error) -> BackendError {
    let stale = match &error {
        zbus::Error::FDO(fdo) => matches!(
            fdo.as_ref(),
            zbus::fdo::Error::UnknownObject(_)
                | zbus::fdo::Error::NameHasNoOwner(_)
                | zbus::fdo::Error::ServiceUnknown(_)
        ),
        zbus::Error::MethodError(name, _, _) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.UnknownObject"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
                | "org.freedesktop.DBus.Error.ServiceUnknown"
        ),
        _ => false,
    };
    let permission_denied = match &error {
        zbus::Error::FDO(fdo) => matches!(
            fdo.as_ref(),
            zbus::fdo::Error::AccessDenied(_) | zbus::fdo::Error::AuthFailed(_)
        ),
        zbus::Error::MethodError(name, _, _) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.AccessDenied" | "org.freedesktop.DBus.Error.AuthFailed"
        ),
        _ => false,
    };
    let source = error.into();
    if stale {
        BackendError::ObjectUnavailable(node_id, source)
    } else if permission_denied {
        BackendError::PermissionDenied { node_id, source }
    } else {
        BackendError::DbusCall { node_id, source }
    }
}

// GetActions returns localized presentation metadata on some providers.
// Resolve execution names through the indexed public API, never array defaults.
async fn read_public_actions(proxy: &ActionProxy<'_>) -> zbus::Result<Vec<atspi::Action>> {
    let count = proxy.n_actions().await?;
    if !(0..=256).contains(&count) {
        return Err(zbus::Error::Failure(
            "invalid public action count".to_owned(),
        ));
    }
    let mut actions = Vec::with_capacity(count as usize);
    for index in 0..count {
        actions.push(atspi::Action {
            name: proxy.get_name(index).await?,
            description: proxy.get_description(index).await.unwrap_or_default(),
            keybinding: proxy.get_key_binding(index).await.unwrap_or_default(),
        });
    }
    Ok(actions)
}

fn map_actions(actions: Vec<atspi::Action>) -> Vec<SemanticAction> {
    actions
        .into_iter()
        .enumerate()
        .map(|(index, action)| SemanticAction {
            index: index as i32,
            name: action.name,
            description: nonempty(action.description),
            keybinding: nonempty(action.keybinding),
        })
        .collect()
}

fn select_action_by_name(
    node_id: &str,
    actions: &[SemanticAction],
    requested_name: &str,
) -> Result<SemanticAction, BackendError> {
    let exact: Vec<_> = actions
        .iter()
        .filter(|action| action.name == requested_name)
        .collect();
    let matches = if exact.is_empty() {
        actions
            .iter()
            .filter(|action| action.name.eq_ignore_ascii_case(requested_name))
            .collect::<Vec<_>>()
    } else {
        exact
    };

    match matches.as_slice() {
        [action] => Ok((*action).clone()),
        [] => Err(BackendError::ActionNameNotFound {
            node_id: node_id.to_owned(),
            name: requested_name.to_owned(),
            available: format_available_actions(actions),
        }),
        duplicates => Err(BackendError::AmbiguousActionName {
            node_id: node_id.to_owned(),
            name: requested_name.to_owned(),
            indices: duplicates
                .iter()
                .map(|action| action.index.to_string())
                .collect::<Vec<_>>()
                .join(", "),
        }),
    }
}

fn select_convenience_action(
    node_id: &str,
    actions: &[SemanticAction],
) -> Result<SemanticAction, BackendError> {
    if actions.is_empty() {
        return Err(BackendError::NoActions(node_id.to_owned()));
    }
    ["click", "press", "activate"]
        .iter()
        .find_map(|name| {
            actions
                .iter()
                .find(|action| action.name.eq_ignore_ascii_case(name))
        })
        .cloned()
        .ok_or_else(|| BackendError::NoCompatibleAction {
            node_id: node_id.to_owned(),
            available: format_available_actions(actions),
        })
}

fn format_available_actions(actions: &[SemanticAction]) -> String {
    if actions.is_empty() {
        return "  <none>".to_owned();
    }
    actions
        .iter()
        .map(|action| format!("  {} {}", action.index, action.name))
        .collect::<Vec<_>>()
        .join("\n")
}

fn nonempty(value: String) -> Option<String> {
    (!value.trim().is_empty()).then_some(value)
}

async fn read_value(
    timeout: Duration,
    node_id: &str,
    role: Role,
    interfaces: atspi::InterfaceSet,
    proxies: Option<&atspi::proxy::proxy_ext::Proxies<'_>>,
) -> Result<Option<String>, BackendError> {
    if role == Role::PasswordText
        || (!role_allows_text_value(role, interfaces) && !interfaces.contains(Interface::Value))
    {
        return Ok(None);
    }
    let proxies =
        proxies.ok_or_else(|| BackendError::SemanticCache("value proxy unavailable".into()))?;
    if role_allows_text_value(role, interfaces) && interfaces.contains(Interface::Text) {
        let text_proxy: TextProxy<'_> =
            atspi_operation(timeout, "create Text proxy", node_id, proxies.text()).await?;
        let total_count = dbus_operation(
            timeout,
            "read character count",
            node_id,
            text_proxy.character_count(),
        )
        .await?;
        if total_count < 0 {
            return Err(BackendError::SemanticCache(
                "negative Text character count".into(),
            ));
        }
        let count = total_count.min(256);
        let mut text = dbus_operation(
            timeout,
            "read text value",
            node_id,
            text_proxy.get_text(0, count),
        )
        .await?;
        if total_count > count {
            text.push('…');
        }
        return Ok(Some(text));
    }
    if interfaces.contains(Interface::Value) {
        let value_proxy: ValueProxy<'_> =
            atspi_operation(timeout, "create Value proxy", node_id, proxies.value()).await?;
        if let Ok(text) =
            dbus_operation(timeout, "read textual value", node_id, value_proxy.text()).await
            && let Some(text) = nonempty(text)
        {
            return Ok(Some(text));
        }
        return Ok(Some(
            dbus_operation(
                timeout,
                "read numeric value",
                node_id,
                value_proxy.current_value(),
            )
            .await?
            .to_string(),
        ));
    }
    Ok(None)
}

fn text_update_is_verified(requested: &str, readback: &str) -> bool {
    requested == readback
}

fn role_allows_text_value(role: Role, interfaces: atspi::InterfaceSet) -> bool {
    role != Role::PasswordText && interfaces.contains(Interface::EditableText)
}

fn semantic_role_and_input_kind(
    role: Role,
    interfaces: atspi::InterfaceSet,
) -> (SemanticRole, Option<TextInputKind>) {
    let semantic_role =
        SemanticRole::from_atspi(role, interfaces.contains(Interface::EditableText));
    // Providers may expose a location/search bar as an editable ComboBox.
    // Keep the concrete role for structure, but use the common text-input
    // model whenever the public EditableText capability is present.
    let editable_text_control = interfaces.contains(Interface::EditableText);
    let input_kind = editable_text_control.then_some(if role == Role::PasswordText {
        TextInputKind::Password
    } else {
        TextInputKind::Plain
    });
    (semantic_role, input_kind)
}

fn semantic_capabilities(
    interfaces: atspi::InterfaceSet,
    states: &[SemanticState],
    role: SemanticRole,
    input_kind: Option<TextInputKind>,
    atspi_role: Role,
    adjustable_value: bool,
) -> Vec<SemanticCapability> {
    let mut capabilities = Vec::new();
    if interfaces.contains(Interface::Selection) {
        capabilities.push(SemanticCapability::SelectChildren);
        if role == SemanticRole::List
            && !states.contains(&SemanticState::Other("multiselectable".to_owned()))
        {
            capabilities.push(SemanticCapability::SelectCurrentChild);
        }
    }
    if role == SemanticRole::Table
        && interfaces.contains(Interface::Table)
        && !states.contains(&SemanticState::Other("multiselectable".to_owned()))
    {
        capabilities.push(SemanticCapability::SelectCurrentTableRow);
    }
    if input_kind == Some(TextInputKind::Plain)
        && interfaces.contains(Interface::EditableText)
        && states.contains(&SemanticState::Editable)
        && !states.contains(&SemanticState::ReadOnly)
        // Atomic single-line editing must not replace an entire document buffer.
        && !states.contains(&SemanticState::Other("multi-line".to_owned()))
    {
        capabilities.push(SemanticCapability::EditText);
    }
    if !matches!(atspi_role, Role::ProgressBar | Role::LevelBar)
        && interfaces.contains(Interface::Value)
        && states.contains(&SemanticState::Enabled)
        && !states.contains(&SemanticState::ReadOnly)
        && adjustable_value
    {
        capabilities.push(SemanticCapability::Value);
    }
    capabilities
}

async fn read_adjustable_value_metadata(
    timeout: Duration,
    node_id: &str,
    proxies: Option<&atspi::proxy::proxy_ext::Proxies<'_>>,
) -> Option<ValueMetadata> {
    let value = atspi_operation(timeout, "create Value proxy", node_id, proxies?.value())
        .await
        .ok()?;
    let metadata = ValueMetadata {
        current: dbus_operation(
            timeout,
            "read current Value",
            node_id,
            value.current_value(),
        )
        .await
        .ok()?,
        minimum: dbus_operation(
            timeout,
            "read minimum Value",
            node_id,
            value.minimum_value(),
        )
        .await
        .ok()?,
        maximum: dbus_operation(
            timeout,
            "read maximum Value",
            node_id,
            value.maximum_value(),
        )
        .await
        .ok()?,
        increment: dbus_operation(
            timeout,
            "read Value increment",
            node_id,
            value.minimum_increment(),
        )
        .await
        .ok()?,
    };
    metadata.is_usable().then_some(metadata)
}

async fn read_geometry(
    timeout: Duration,
    node_id: &str,
    proxy: &atspi::proxy::accessible::AccessibleProxy<'_>,
) -> Option<Geometry> {
    let component = ComponentProxy::builder(proxy.inner().connection())
        .destination(proxy.inner().destination())
        .ok()?
        .path(proxy.inner().path())
        .ok()?
        .build()
        .await
        .ok()?;
    let (x, y, width, height) = dbus_operation(
        timeout,
        "read geometry",
        node_id,
        component.get_extents(CoordType::Screen),
    )
    .await
    .ok()?;
    Some(Geometry {
        x,
        y,
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_failure_remains_partial_without_a_fabricated_child() {
        let mut parent = SemanticNode {
            runtime_id: RuntimeNodeId::new(1),
            backend_locator: BackendLocator::new(":1.2", "/parent"),
            index_in_parent: None,
            role: SemanticRole::Container,
            name: None,
            description: None,
            value: None,
            text_input_kind: None,
            states: Vec::new(),
            actions: Vec::new(),
            capabilities: Vec::new(),
            children: Vec::new(),
            truncations: Vec::new(),
            debug: Default::default(),
        };
        let mut child = parent.clone();
        child.runtime_id = RuntimeNodeId::new(2);
        child.backend_locator = BackendLocator::new(":1.2", "/child");
        child.index_in_parent = Some(3);
        append_child_result(&mut parent, Ok(child.clone())).unwrap();
        append_child_result(
            &mut parent,
            Err(BackendError::OperationTimeout {
                operation: "read role",
                node_id: "missing-child".into(),
                timeout_ms: 1,
            }),
        )
        .unwrap();
        assert_eq!(parent.children, vec![child]);
        assert!(matches!(
            &parent.truncations[..],
            [TreeTruncation::OperationTimeout {
                operation: "read role",
                ..
            }]
        ));
    }

    #[test]
    fn session_environment_summary_redacts_connection_values() {
        let environment = SessionEnvironment {
            xdg_session_type: Some("x11".into()),
            dbus_session_bus_address: Some("unix:path=/secret/session-bus".into()),
            display: Some(":99".into()),
            wayland_display: None,
        };
        let summary = environment.summary();
        assert_eq!(
            summary,
            "XDG_SESSION_TYPE=x11, DBUS_SESSION_BUS_ADDRESS=<set>, DISPLAY=<set>, WAYLAND_DISPLAY=<unset>"
        );
        assert!(!summary.contains("secret") && !summary.contains(":99"));
    }

    fn test_event(path: &str) -> crate::events::NormalizedEvent {
        crate::events::NormalizedEvent::NodePropertyChanged {
            locator: BackendLocator::new(":1.2", path),
            property: "accessible-name".to_owned(),
        }
    }

    fn test_subscription(
        capacity: usize,
    ) -> (
        tokio::sync::mpsc::Sender<crate::events::NormalizedEvent>,
        EventSubscription,
    ) {
        let (sender, receiver) = tokio::sync::mpsc::channel(capacity);
        let resync_required = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicU64::new(0));
        let notify = Arc::new(tokio::sync::Notify::new());
        (
            sender,
            EventSubscription {
                statistics: Arc::new(EventQueueStatistics::default()),
                receiver,
                resync_required,
                dropped,
                notify,
                producer: None,
            },
        )
    }

    fn send_test_event(
        sender: &tokio::sync::mpsc::Sender<crate::events::NormalizedEvent>,
        subscription: &EventSubscription,
        path: &str,
    ) {
        subscription.statistics.receive(sender);
        deliver_event(
            sender,
            test_event(path),
            &subscription.resync_required,
            &subscription.dropped,
            &subscription.notify,
        )
        .unwrap();
    }

    fn applications() -> Vec<ApplicationRef> {
        ["Firefox", "GNOME Settings", "GNOME Text Editor"]
            .into_iter()
            .enumerate()
            .map(|(index, name)| ApplicationRef {
                index: index + 1,
                name: name.to_owned(),
                backend_locator: BackendLocator::new(":1.1", format!("/app/{index}")),
            })
            .collect()
    }

    fn actions(names: &[&str]) -> Vec<SemanticAction> {
        names
            .iter()
            .enumerate()
            .map(|(index, name)| SemanticAction {
                index: index as i32,
                name: (*name).to_owned(),
                description: None,
                keybinding: None,
            })
            .collect()
    }

    #[test]
    fn selects_application_by_exact_or_unique_partial_name() {
        let apps = applications();
        assert_eq!(
            AtspiBackend::select_application(&apps, Some("firefox"), None)
                .unwrap()
                .name,
            "Firefox"
        );
        assert_eq!(
            AtspiBackend::select_application(&apps, Some("settings"), None)
                .unwrap()
                .name,
            "GNOME Settings"
        );
        assert_eq!(
            AtspiBackend::select_application(&apps, None, Some(3))
                .unwrap()
                .name,
            "GNOME Text Editor"
        );
    }

    #[test]
    fn rejects_ambiguous_application_name() {
        let apps = applications();
        assert!(matches!(
            AtspiBackend::select_application(&apps, Some("gnome"), None),
            Err(BackendError::AmbiguousApplication { .. })
        ));
    }

    #[test]
    fn rejects_duplicate_exact_application_names() {
        let mut apps = applications();
        apps.push(ApplicationRef {
            index: 4,
            name: "Firefox".to_owned(),
            backend_locator: BackendLocator::new(":1.4", "/app/duplicate"),
        });
        assert!(matches!(
            AtspiBackend::select_application(&apps, Some("firefox"), None),
            Err(BackendError::AmbiguousApplication { .. })
        ));
    }

    #[test]
    fn action_name_prefers_exact_then_ascii_case_insensitive_match() {
        let available = actions(&["click", "Press"]);
        assert_eq!(
            select_action_by_name("node", &available, "Press")
                .unwrap()
                .index,
            1
        );
        assert_eq!(
            select_action_by_name("node", &available, "CLICK")
                .unwrap()
                .index,
            0
        );
    }

    #[test]
    fn missing_action_name_reports_available_actions() {
        let error =
            select_action_by_name("node", &actions(&["click", "show-menu"]), "press").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("action \"press\" was not found"));
        assert!(message.contains("  0 click"));
        assert!(message.contains("  1 show-menu"));
    }

    #[test]
    fn duplicate_action_name_is_rejected() {
        let error =
            select_action_by_name("node", &actions(&["click", "click"]), "click").unwrap_err();
        assert!(matches!(error, BackendError::AmbiguousActionName { .. }));
        assert!(error.to_string().contains("matching indices: 0, 1"));
    }

    #[test]
    fn convenience_activate_never_falls_back_to_the_first_action() {
        let error = select_convenience_action("node", &actions(&["delete", "open", "properties"]))
            .unwrap_err();
        assert!(matches!(error, BackendError::NoCompatibleAction { .. }));
    }

    #[test]
    fn password_role_never_allows_text_value_reads() {
        let editable_text = atspi::InterfaceSet::new(Interface::EditableText);
        assert!(role_allows_text_value(Role::Entry, editable_text));
        assert!(role_allows_text_value(Role::Text, editable_text));
        assert!(role_allows_text_value(Role::Editbar, editable_text));
        assert!(role_allows_text_value(Role::ComboBox, editable_text));
        assert!(!role_allows_text_value(Role::PasswordText, editable_text));
    }

    #[test]
    fn password_role_and_atspi_sensitive_state_are_independent() {
        let editable_text = atspi::InterfaceSet::new(Interface::EditableText);
        assert_eq!(
            semantic_role_and_input_kind(Role::Text, editable_text),
            (SemanticRole::TextInput, Some(TextInputKind::Plain))
        );
        assert_eq!(
            semantic_role_and_input_kind(Role::PasswordText, editable_text),
            (SemanticRole::TextInput, Some(TextInputKind::Password))
        );
    }

    #[test]
    fn editable_combobox_uses_plain_text_input_model() {
        let mut editable = InterfaceSet::new(Interface::Accessible);
        editable.insert(Interface::EditableText);
        assert_eq!(
            semantic_role_and_input_kind(Role::ComboBox, editable),
            (SemanticRole::ComboBox, Some(TextInputKind::Plain))
        );
    }

    #[test]
    fn editable_write_requires_exact_authoritative_readback() {
        assert!(text_update_is_verified(
            "https://www.example.org",
            "https://www.example.org"
        ));
        assert!(!text_update_is_verified(
            "https://www.example.org",
            "https://www.example.com"
        ));
    }

    #[test]
    fn selection_interface_maps_to_container_selection_capability() {
        assert_eq!(
            semantic_capabilities(
                Interface::Selection.into(),
                &[],
                SemanticRole::List,
                None,
                Role::List,
                false,
            ),
            vec![
                SemanticCapability::SelectChildren,
                SemanticCapability::SelectCurrentChild,
            ]
        );
        assert!(
            semantic_capabilities(
                Interface::Action.into(),
                &[],
                SemanticRole::Button,
                None,
                Role::Button,
                false,
            )
            .is_empty()
        );
        assert_eq!(
            semantic_capabilities(
                Interface::Selection.into(),
                &[SemanticState::Other("multiselectable".to_owned())],
                SemanticRole::List,
                None,
                Role::List,
                false,
            ),
            vec![SemanticCapability::SelectChildren]
        );
    }

    #[test]
    fn target_specific_readback_rejects_null_or_different_current_objects() {
        let intended = BackendLocator::new(":1.2", "/item/beta");
        let other = BackendLocator::new(":1.2", "/item/alpha");

        assert!(!selected_object_matches(&intended, None));
        assert!(!selected_object_matches(&intended, Some(other.clone())));
        assert!(selected_object_matches(&intended, Some(intended.clone())));
        assert!(!selected_row_matches_target(
            &intended,
            1,
            &[1],
            Some(other)
        ));
        assert!(selected_row_matches_target(
            &intended,
            1,
            &[1],
            Some(intended.clone())
        ));
    }

    #[test]
    fn public_table_cell_span_reply_shapes_preserve_unknown_and_invalid_evidence() {
        let call = zbus::Message::method_call("/cell", "GetRowColumnSpan")
            .unwrap()
            .build(&())
            .unwrap();
        let legacy = zbus::Message::method_return(&call.header())
            .unwrap()
            .build(&(3i32, 0i32, 1i32, 1i32))
            .unwrap();
        let current = zbus::Message::method_return(&call.header())
            .unwrap()
            .build(&(true, 3i32, 0i32, 1i32, 1i32))
            .unwrap();
        let unknown = zbus::Message::method_return(&call.header())
            .unwrap()
            .build(&(false, 3i32, 0i32, 1i32, 1i32))
            .unwrap();
        let invalid = zbus::Message::method_return(&call.header())
            .unwrap()
            .build(&(-1i32, 0i32, 0i32, 1i32))
            .unwrap();
        let malformed = zbus::Message::method_return(&call.header())
            .unwrap()
            .build(&(3i32, 0i32, 1i32))
            .unwrap();
        assert_eq!(table_cell_span_position(&legacy), Some((3, 0)));
        assert_eq!(table_cell_span_position(&current), Some((3, 0)));
        for reply in [unknown, invalid, malformed] {
            assert_eq!(table_cell_span_position(&reply), None);
        }
    }

    #[test]
    fn editable_capability_requires_plain_text_interface_and_editable_state() {
        let mut interfaces = atspi::InterfaceSet::new(Interface::EditableText);
        interfaces.insert(Interface::Text);
        assert_eq!(
            semantic_capabilities(
                interfaces,
                &[SemanticState::Editable],
                SemanticRole::TextInput,
                Some(TextInputKind::Plain),
                Role::Entry,
                false,
            ),
            vec![SemanticCapability::EditText]
        );
        assert!(
            semantic_capabilities(
                interfaces,
                &[SemanticState::Editable, SemanticState::ReadOnly],
                SemanticRole::TextInput,
                Some(TextInputKind::Plain),
                Role::Entry,
                false,
            )
            .is_empty()
        );
        assert!(
            semantic_capabilities(
                interfaces,
                &[SemanticState::Editable],
                SemanticRole::TextInput,
                Some(TextInputKind::Password),
                Role::PasswordText,
                false,
            )
            .is_empty()
        );
        assert!(
            semantic_capabilities(
                interfaces,
                &[],
                SemanticRole::TextInput,
                Some(TextInputKind::Plain),
                Role::Entry,
                false,
            )
            .is_empty()
        );
    }

    #[test]
    fn value_capability_requires_qualified_adjustable_role_and_metadata() {
        let interfaces = Interface::Value.into();
        let states = [SemanticState::Enabled];
        assert_eq!(
            semantic_capabilities(
                interfaces,
                &states,
                SemanticRole::Slider,
                None,
                Role::Slider,
                true,
            ),
            vec![SemanticCapability::Value]
        );
        assert!(
            semantic_capabilities(
                interfaces,
                &states,
                SemanticRole::Slider,
                None,
                Role::Slider,
                false,
            )
            .is_empty()
        );
        assert!(
            semantic_capabilities(
                interfaces,
                &states,
                SemanticRole::Slider,
                None,
                Role::ScrollBar,
                true,
            )
            .contains(&SemanticCapability::Value)
        );
        assert!(
            semantic_capabilities(
                interfaces,
                &states,
                SemanticRole::ProgressBar,
                None,
                Role::ProgressBar,
                true,
            )
            .is_empty()
        );
    }

    #[test]
    fn multiline_editable_document_is_not_atomic_editable() {
        let mut interfaces = atspi::InterfaceSet::new(Interface::EditableText);
        interfaces.insert(Interface::Text);
        assert!(
            semantic_capabilities(
                interfaces,
                &[
                    SemanticState::Editable,
                    SemanticState::Other("multi-line".to_owned())
                ],
                SemanticRole::TextInput,
                Some(TextInputKind::Plain),
                Role::Entry,
                false,
            )
            .is_empty()
        );
    }

    #[test]
    fn application_get_children_repairs_cached_root_relationships() {
        let root = BackendLocator::new(":1.2", "/root");
        let window = ObjectRefOwned::from_static_str_unchecked(":1.2", "/window");
        let mut records = vec![BulkAccessibleRecord {
            locator: BackendLocator::new(":1.2", "/window"),
            application: Some(root.clone()),
            parent: Some(BackendLocator::new(":1.2", "/wrong-parent")),
            index_in_parent: Some(7),
            child_count: Some(0),
            explicit_children: None,
            interfaces: Interface::Accessible.into(),
            name: Some("Window".to_owned()),
            role: Role::Frame,
            description: None,
            states: Default::default(),
            actions: Vec::new(),
            value: None,
            adjustable_value: false,
        }];
        repair_root_relationships(&mut records, &root, &[window]);
        assert_eq!(records[0].parent.as_ref(), Some(&root));
        assert_eq!(records[0].index_in_parent, Some(0));
    }

    #[test]
    fn classifies_unknown_object_as_stale() {
        let error = zbus::Error::FDO(Box::new(zbus::fdo::Error::UnknownObject("gone".to_owned())));
        assert!(matches!(
            map_dbus_error("node".to_owned(), error),
            BackendError::ObjectUnavailable(_, _)
        ));
    }

    #[test]
    fn classifies_application_gone_as_stale() {
        let error = zbus::Error::FDO(Box::new(zbus::fdo::Error::ServiceUnknown(
            "application gone".to_owned(),
        )));
        assert!(matches!(
            map_dbus_error("node".to_owned(), error),
            BackendError::ObjectUnavailable(_, _)
        ));
    }

    #[tokio::test]
    async fn remote_operation_timeout_is_bounded_and_classified() {
        let error = dbus_operation(
            Duration::from_millis(1),
            "test operation",
            "node",
            std::future::pending::<zbus::Result<()>>(),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            BackendError::OperationTimeout {
                operation: "test operation",
                node_id,
                ..
            } if node_id == "node"
        ));
    }

    #[tokio::test]
    async fn bounded_event_delivery_preserves_normal_events() {
        let (sender, mut subscription) = test_subscription(2);
        send_test_event(&sender, &subscription, "/one");
        assert!(matches!(
            subscription.recv().await,
            Some(EventDelivery::Event(
                crate::events::NormalizedEvent::NodePropertyChanged { locator, .. }
            )) if locator.object_path() == "/one"
        ));
        assert!(subscription.take_resync().is_none());
    }

    #[test]
    fn event_overflow_requests_one_resync_and_counts_all_drops() {
        let (sender, subscription) = test_subscription(1);
        send_test_event(&sender, &subscription, "/queued");
        send_test_event(&sender, &subscription, "/dropped-one");
        send_test_event(&sender, &subscription, "/dropped-two");
        assert!(matches!(
            subscription.take_resync(),
            Some(EventDelivery::ResyncRequired { dropped: 2 })
        ));
        assert!(subscription.take_resync().is_none());

        send_test_event(&sender, &subscription, "/next-flood");
        assert!(matches!(
            subscription.take_resync(),
            Some(EventDelivery::ResyncRequired { dropped: 1 })
        ));
    }

    #[tokio::test]
    async fn consumed_overflow_notification_never_looks_like_stream_closure() {
        let (sender, mut subscription) = test_subscription(1);
        send_test_event(&sender, &subscription, "/queued");
        send_test_event(&sender, &subscription, "/dropped");
        assert!(matches!(
            subscription.take_resync(),
            Some(EventDelivery::ResyncRequired { dropped: 1 })
        ));
        assert!(matches!(
            subscription.recv().await,
            Some(EventDelivery::Event(_))
        ));
    }

    #[tokio::test]
    async fn application_view_shutdown_observes_event_producer_exit() {
        let (sender, receiver) = tokio::sync::mpsc::channel(2);
        let producer_sender = sender.clone();
        let (exited_sender, exited_receiver) = tokio::sync::oneshot::channel();
        let producer = tokio::spawn(async move {
            producer_sender.closed().await;
            let _ = exited_sender.send(());
        });
        let mut subscription = EventSubscription {
            statistics: Arc::new(EventQueueStatistics::default()),
            receiver,
            resync_required: Arc::new(AtomicBool::new(false)),
            dropped: Arc::new(AtomicU64::new(0)),
            notify: Arc::new(tokio::sync::Notify::new()),
            producer: Some(producer),
        };
        assert!(subscription.producer_owned());
        assert!(subscription.producer_active());

        assert!(subscription.shutdown().await);

        assert!(!subscription.producer_owned());
        assert!(exited_receiver.await.is_ok());
        assert!(sender.send(test_event("/retired")).await.is_err());
    }

    #[test]
    fn bootstrap_events_are_replayable_and_bootstrap_overflow_forces_resync() {
        let (sender, mut subscription) = test_subscription(2);
        send_test_event(&sender, &subscription, "/during-bootstrap");
        assert!(matches!(
            subscription.try_recv(),
            Ok(crate::events::NormalizedEvent::NodePropertyChanged { locator, .. })
                if locator.object_path() == "/during-bootstrap"
        ));

        send_test_event(&sender, &subscription, "/one");
        send_test_event(&sender, &subscription, "/two");
        send_test_event(&sender, &subscription, "/overflow");
        assert!(matches!(
            subscription.take_resync(),
            Some(EventDelivery::ResyncRequired { dropped: 1 })
        ));
    }

    #[test]
    fn ten_thousand_events_remain_bounded_with_one_pending_resync() {
        let (sender, subscription) = test_subscription(4);
        for _ in 0..10_000 {
            send_test_event(&sender, &subscription, "/storm");
        }
        assert_eq!(subscription.queue_depth(), 4);
        assert!(matches!(
            subscription.take_resync(),
            Some(EventDelivery::ResyncRequired { dropped: 9996 })
        ));
        assert!(subscription.take_resync().is_none());
        let metrics = subscription.statistics();
        assert_eq!(metrics["received"], 10_000);
        assert_eq!(metrics["high_water"], 4);
        assert_eq!(metrics["resync_requests"], 1);
    }
}
