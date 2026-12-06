use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use crossterm::event::KeyEvent;
use ratatui::Frame;

use crate::{
    backend::{
        ApplicationRef, BackendError, BootstrapStrategy, DesktopBackend, EventDelivery,
        EventSubscription, InspectOptions,
    },
    capability::{
        CapabilityGraph, CapabilityOperation, Effect as CapabilityEffect, HumanCapability,
        KeyboardPrimitive,
    },
    content::{
        ContentCacheBudget, ContentCompleteness, ContentRuntime, MaterializationBudget,
        SearchBudget, SearchState,
    },
    events::{DirtyScope, NormalizedEvent, coalesce_dirty_scopes},
    semantic::{
        BackendLocator, LARGE_TREE_RELATION_CANDIDATE_LIMIT, RelationPriorityContext,
        RuntimeNodeId, SemanticAction, SemanticCache, SemanticCapability, SemanticRole,
        SemanticState, schedule_on_demand_relations, schedule_relation_candidates,
    },
    transcompile::{
        ChoiceCatalog, ChoiceOptions, CommandHierarchy, InteractionScopeId, InteractionScopes,
        LayoutAnalysis, PresentationMode, RegionPresentationContext, RegionPresentationKind,
        SceneBinding, SceneElement, SceneElementId, SceneElementKind, SpatialEvidenceIndex,
        SpatialProbeBudget, SpatialRegion, SpatialRegionId, TuiScene, analyze_regions,
        compile_legacy_scene, compile_scene, compress_content_scene,
        infer_layout_with_presentations, refine_layout_demands_from_scene, region_focus_order,
    },
};

use super::{
    action::{InteractionCapability, UiIntent, is_current_action_target, resolve_action},
    actuation::{
        ActuationError, ActuationStrategy, ActuationTrace, DeliveryStatus, NativeInputDelivery,
        SemanticActionKind, SemanticActuation,
    },
    choice_overlay::{ChoiceOverlay, ChoiceOverlayOutcome},
    content_view::{ContentViewCommand, ContentViewMode, ContentViewState, move_index},
    edit::{EditCommand, EditSession, key_to_edit_command},
    external_text::{ExternalTextSession, HandlerOutcome},
    focus::{FocusModel, Viewport},
    hit_test::{HitInteraction, HitMap},
    input::{MouseIntent, key_to_intent},
    observation::{
        ActuationObserver, ObservationPolicy, ObservationResult, ObservationStatus,
        SurfaceSnapshot, SurfaceSnapshotRefresher,
    },
    operation::{
        BackendOperation, SemanticOperation, resolve_backend_operation,
        resolve_cached_node_operation, resolve_choice_backend_operation,
    },
    palette::{CommandPalette, PaletteOutcome},
    region_navigation::RegionNavigator,
    renderer::{
        ChoiceRender, ContentRender, InlineContentRender, InlineViewport, PaletteRender, RenderContext,
        render_in_area,
    },
    transition::{
        ConditionRefresh, OperationAuthority, TransitionCondition, TransitionEvaluation,
        TransitionObservation, TransitionOutcome, TransitionReport,
    },
};

#[cfg(feature = "agent")]
mod agent;
#[cfg(feature = "agent")]
pub use agent::{AgentExecutionError, AgentObservation};

pub struct TuiApplication {
    capture_task:
        Option<tokio::task::JoinHandle<Result<CaptureCompletion, crate::runtime::RuntimeError>>>,
    capture_ticket: Option<crate::runtime::OperationTicket>,
    runtime: crate::runtime::RuntimeSession,
    modality_ticket: Option<crate::runtime::OperationTicket>,
    runtime_status_visible: bool,
    help_visible: Option<super::help::HelpContext>,
    help_scroll: u16,
    modality_socket: Option<std::path::PathBuf>,
    modality_remote: bool,
    modality_view: Option<super::modality_view::ModalityView>,
    modality_task: Option<tokio::task::JoinHandle<String>>,
    modality_progress: Option<std::sync::Arc<std::sync::Mutex<String>>>,
    modality_cancel: crate::modality::CancellationToken,
    materialized_artifacts: Vec<crate::modality::materialize::MaterializedArtifact>,
    backend: DesktopBackend,
    native_input: NativeInputDelivery,
    application_locator: crate::semantic::BackendLocator,
    inspect_options: InspectOptions,
    settle_delay: Duration,
    cache: SemanticCache,
    capability_graph: CapabilityGraph,
    event_subscription: EventSubscription,
    event_stream_available: bool,
    presentation_mode: PresentationMode,
    spatial_layout: bool,
    layout_analysis: Option<LayoutAnalysis>,
    spatial_evidence: Option<SpatialEvidenceIndex>,
    /// Presentation-only geometric arrangement of the current scene.
    canvas: Option<super::canvas::SceneCanvas>,
    canvas_stamp: Option<u64>,
    active_region: Option<SpatialRegionId>,
    inline_materialized_extent: usize,
    scene: TuiScene,
    scene_cache_generation: u64,
    scopes: InteractionScopes,
    commands: CommandHierarchy,
    choices: ChoiceCatalog,
    recent_commands: HashMap<RuntimeNodeId, u32>,
    scope_focus_history: HashMap<InteractionScopeId, FocusAnchor>,
    focus: FocusModel,
    viewport: Viewport,
    inline_scroll: Viewport,
    inline_viewport: Option<InlineViewport>,
    viewport_height: u16,
    viewport_width: u16,
    hit_map: HitMap,
    status: String,
    changes: super::changes::Changes,
    application_locked: bool,
    application_available: bool,
    backend_available: bool,
    external_text_handler_available: bool,
    edit_session: Option<EditSession>,
    refresh_cancel: crate::modality::CancellationToken,
    external_text_requested: bool,
    external_text_target: Option<(RuntimeNodeId, BackendLocator, String)>,
    command_palette: Option<CommandPalette>,
    #[cfg(feature = "agent")]
    published_directory: Option<(u64, HashMap<String, super::palette::DirectorySelection>)>,
    choice_overlay: Option<ChoiceOverlay>,
    content: ContentRuntime,
    document: crate::transcompile::document::TuiDocument,
    decision_annotation_mode: crate::transcompile::document::annotations::AnnotationMode,
    content_view: Option<ContentViewState>,
    content_return: Option<ContentViewState>,
    reader_stale_fallbacks: u64,
}

#[derive(Clone, Debug)]
struct FocusAnchor {
    scene_id: SceneElementId,
    runtime_id: RuntimeNodeId,
    locator: BackendLocator,
}

struct CaptureCompletion {
    candidate: crate::modality::ModalityCandidate,
    modality: crate::modality::ExternalModality,
    artifact: crate::modality::materialize::MaterializedArtifact,
}

struct ActionObservationResult {
    report: TransitionReport,
    invocation_accepted: bool,
    rejection: Option<BackendError>,
}

impl TuiApplication {
    pub fn begin_refresh_wait(&mut self) -> crate::modality::CancellationToken {
        self.refresh_cancel = crate::modality::CancellationToken::default();
        self.status = "Reading application — Esc cancels acquisition".into();
        self.refresh_cancel.clone()
    }

    fn field_text_receipt(text: &str) -> String {
        format!(
            "Only target field text matched ({} chars)",
            text.chars().count()
        )
    }

    fn receipt_target(&self, target: RuntimeNodeId) -> String {
        let label = self
            .document
            .operation_label(target)
            .map(|l| l.display_label)
            .unwrap_or_else(|| "Control".into());
        format!("{label} #{target}")
    }

    /// Paint feedback before a key starts bounded application I/O. Local
    /// navigation and search remain immediate and do not show a busy state.
    pub fn prepare_key_feedback(&mut self, key: crossterm::event::KeyEvent) -> bool {
        use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
        if key.kind == KeyEventKind::Release {
            return false;
        }
        let palette_group = self.command_palette.as_ref().is_some_and(|palette| {
            palette
                .entries()
                .get(palette.selected())
                .is_some_and(|entry| entry.group)
        });
        let submits = key.code == KeyCode::Enter && !palette_group;
        let applies_text = self.edit_session.is_some()
            && key.code == KeyCode::Char('s')
            && key.modifiers.contains(KeyModifiers::CONTROL);
        let refreshes = key.code == KeyCode::Char('r')
            && self.edit_session.is_none()
            && self.command_palette.is_none()
            && self.content_view.is_none();
        if submits || applies_text || refreshes {
            self.status = "Working — waiting for the application…".into();
            true
        } else {
            false
        }
    }

    pub fn is_available(&self) -> bool {
        self.application_available && self.backend_available
    }

    pub fn transport_available(&self) -> bool {
        self.backend_available
    }

    /// A healthy transport may be reused for a fresh public enumeration. This
    /// carries no application authority; exact user selection still creates a
    /// new generation and fresh bindings.
    pub fn selection_transport(&self) -> Option<DesktopBackend> {
        self.backend_available.then(|| self.backend.clone())
    }

    /// The application selector is a top-level user action. Keep ordinary
    /// scene use available while refusing to steal text or overlay input.
    pub fn accepts_application_selector_shortcut(&self) -> bool {
        !self.is_available()
            || (self.help_visible.is_none()
                && !self.runtime_status_visible
                && !self.changes.visible
                && self.modality_view.is_none()
                && self.edit_session.is_none()
                && self.command_palette.is_none()
                && self.choice_overlay.is_none()
                && self.content_view.is_none())
    }

    pub fn set_application_locked(&mut self, locked: bool) {
        self.application_locked = locked;
    }
    fn inline_scroll_offset(&self) -> u16 {
        self.inline_scroll.offset
    }

    fn desired_inline_materialization_extent(&self) -> usize {
        inline_materialization_budget(self.viewport_height, self.inline_scroll_offset()).visible_blocks
    }

    async fn refresh_inline_materialization(&mut self) {
        if !self.spatial_layout {
            return;
        }
        let budget = inline_materialization_budget(self.viewport_height, self.inline_scroll_offset());
        if budget.visible_blocks <= self.inline_materialized_extent {
            return;
        }
        let roots = self
            .content
            .catalog()
            .models()
            .filter(|model| model.scope_class == crate::content::ContentScopeClass::Primary)
            .filter_map(|model| {
                model
                    .reading_order()
                    .first()
                    .copied()
                    .map(|position| (model.root, position))
            })
            .collect::<Vec<_>>();
        let mut changed = false;
        for (root, position) in roots {
            changed |= self
                .content
                .materialize_viewport(&self.backend, &self.cache, root, position, budget)
                .await
                .is_ok();
        }
        self.inline_materialized_extent = budget.visible_blocks;
        if changed {
            self.replan_spatial_layout();
        }
    }
    pub fn has_pending_work(&self) -> bool {
        self.capture_task.is_some()
            || self.modality_task.is_some()
            || (self.spatial_layout
                && self.desired_inline_materialization_extent() > self.inline_materialized_extent)
            || self
                .content_view
                .as_ref()
                .and_then(|v| v.full_search.as_ref())
                .is_some_and(|s| s.state == SearchState::Running)
    }
    pub fn runtime_status(&self) -> serde_json::Value {
        let mut status = self.runtime.status();
        status["event_queue_depth"] = self.event_subscription.queue_depth().into();
        status["event_queue_capacity"] = self.event_subscription.capacity().into();
        status["event_producer_owned"] = self.event_subscription.producer_owned().into();
        status["event_producer_active"] = self.event_subscription.producer_active().into();
        status["events"] = self.event_subscription.statistics();
        status["temporary_artifacts"] = self.materialized_artifacts.len().into();
        status["cache_nodes"] = self.cache.node_count().into();
        status["cache_locators"] = self.cache.locator_count().into();
        status["full_snapshots"] = self.cache.full_snapshot_count().into();
        status["scene_bindings"] = self
            .scene
            .elements
            .iter()
            .filter(|element| element.binding.is_some())
            .count()
            .into();
        status["interaction_scopes"] = self.scopes.scopes().count().into();
        status["scope_focus_history"] = self.scope_focus_history.len().into();
        status["recent_commands"] = self.recent_commands.len().into();
        let content_cache = self.content.cache_metrics();
        status["content_cache"] = serde_json::json!({
            "ranges": content_cache.ranges,
            "bytes": content_cache.bytes,
            "evictions": content_cache.evictions,
        });
        status["focused_scene"] = self.focus.current().map(SceneElementId::get).into();
        status["focused_runtime"] = self
            .focus
            .current()
            .and_then(|id| self.scene.element(id))
            .and_then(|el| el.binding.as_ref())
            .map(|b| b.runtime_id.get())
            .into();
        status["reader"] = self
            .content_view
            .as_ref()
            .map(|view| {
                serde_json::json!({
                    "root_runtime": view.root.get(),
                    "position": view.position.get(),
                    "mode": format!("{:?}", view.mode),
                })
            })
            .unwrap_or(serde_json::Value::Null);
        status["reader_stale_fallbacks"] = self.reader_stale_fallbacks.into();
        let text_capabilities = self.content.text_capability_counts();
        status["text_capabilities"] = serde_json::json!({
            "unsupported": text_capabilities[0],
            "declared": text_capabilities[1],
            "verified": text_capabilities[2],
            "quarantined": text_capabilities[3],
        });
        status
    }

    /// Surface a recoverable product-shell error without mutating semantic
    /// cache state. Used when an explicitly registered launcher fails.
    pub fn set_shell_status(&mut self, message: impl Into<String>) {
        self.status = message.into();
    }

    pub fn take_external_text_request(&mut self) -> bool {
        std::mem::take(&mut self.external_text_requested)
    }

    /// Attach the opt-in relation archive to this application's current scope.
    pub fn configure_relation_store(
        &mut self,
        path: &std::path::Path,
        context: &str,
    ) -> Result<(), String> {
        self.changes.attach_store(path, context)
    }

    pub fn set_terminal_attached(&mut self, attached: bool) {
        self.runtime.set_terminal_attached(attached);
        // Preserve semantic focus/Reader offsets; the next draw recomputes
        // rectangles for the current terminal dimensions, not old screen rows.
        self.hit_map = HitMap::default();
        tracing::debug!(status = %self.runtime_status(), "terminal attachment changed");
    }

    pub fn begin_terminal_reattach(&mut self) {
        self.runtime.begin_terminal_reattach();
    }

    /// Suspension pauses terminal ownership, not application authority. Read
    /// current public semantics again because the GUI may have changed while
    /// this process was stopped.
    pub async fn refresh_after_terminal_resume(&mut self) {
        self.check_application_available().await;
        if self.application_available {
            self.full_reload(Some(
                "Resumed; refreshed current application semantics".into(),
            ))
            .await;
        }
    }

    async fn application_gone(&mut self) {
        self.application_available = false;
        self.runtime.invalidate_application();
        self.modality_cancel.cancel();
        self.modality_progress = None;
        if let Some(task) = self.capture_task.take() {
            task.abort();
        }
        self.capture_ticket = None;
        self.modality_ticket = None;
        if let Some(task) = self.modality_task.take() {
            task.abort();
        }
        self.edit_session = None;
        self.external_text_requested = false;
        self.external_text_target = None;
        self.content_view = None;
        self.content_return = None;
        self.modality_view = None;
        self.choice_overlay = None;
        self.command_palette = None;
        self.recent_commands.clear();
        self.scope_focus_history.clear();
        self.materialized_artifacts.clear();
        self.hit_map = HitMap::default();
        let event_producer_graceful = self.event_subscription.shutdown().await;
        self.status = if self.application_locked {
            "The selected application is no longer available. Reopen the terminal to reconnect."
        } else {
            "Application is no longer available. Tasks discarded. F5: search again; b: applications; d: diagnostics; q: quit."
        }.into();
        tracing::debug!(
            target: "gui2tui::product",
            event_producer_graceful,
            status = %self.runtime_status(),
            "application generation invalidated"
        );
    }

    /// Retire application-owned asynchronous work before the Tokio runtime is
    /// dropped. Terminal restoration remains owned by the product shell.
    pub async fn shutdown(&mut self) {
        self.application_available = false;
        self.runtime.invalidate_application();
        self.modality_cancel.cancel();
        self.modality_progress = None;
        if let Some(task) = self.capture_task.take() {
            task.abort();
        }
        if let Some(task) = self.modality_task.take() {
            task.abort();
        }
        self.capture_ticket = None;
        self.modality_ticket = None;
        self.recent_commands.clear();
        self.scope_focus_history.clear();
        let event_producer_graceful = self.event_subscription.shutdown().await;
        tracing::debug!(
            target: "gui2tui::product",
            event_producer_graceful,
            status = %self.runtime_status(),
            "application view shutdown completed"
        );
    }

    /// Replace the application-owned view from one exact item in a fresh
    /// public enumeration. Descriptive names never enter this authority path.
    pub async fn select_fresh_application(
        &mut self,
        backend: DesktopBackend,
        application: ApplicationRef,
    ) {
        self.application_gone().await;
        let retained_backend = backend.clone();
        match Self::new_selected(
            backend,
            application,
            self.inspect_options,
            self.settle_delay,
            // A fresh generation must start from the selected application's
            // current public tree. The AT-SPI cache can retain a destroyed
            // surface after a missed removal event, so it is an optimization
            // source for initial startup, not fresh application authority.
            BootstrapStrategy::Walk,
            self.event_subscription.capacity(),
            self.presentation_mode,
            self.spatial_layout,
            (
                self.viewport_width.saturating_add(2),
                self.viewport_height.saturating_add(3),
            ),
            self.external_text_handler_available,
        )
        .await
        {
            Ok(mut fresh) => {
                fresh.configure_modality_client(self.modality_socket.clone());
                fresh.configure_modality_remote(self.modality_remote);
                let mut runtime = std::mem::take(&mut self.runtime);
                runtime.open_application(fresh.application_locator.clone());
                fresh.runtime = runtime;
                if let Some(generation) = fresh.runtime.generation() {
                    fresh.capability_graph = CapabilityGraph::new(
                        fresh.runtime.id.clone(),
                        generation,
                        &fresh.cache,
                        &fresh.scopes,
                    );
                    apply_human_capability_projection(
                        &mut fresh.scene,
                        &mut fresh.commands,
                        &mut fresh.capability_graph,
                    );
                }
                *self = fresh;
                tracing::debug!(
                    target: "gui2tui::product",
                    status = %self.runtime_status(),
                    "user selected fresh application generation"
                );
            }
            Err(error) => {
                self.backend = retained_backend;
                self.backend_available = true;
                self.status = format!(
                    "Selected application is no longer available. Choose a current application: {error}"
                );
            }
        }
    }

    pub fn configure_modality_client(&mut self, socket: Option<std::path::PathBuf>) {
        self.runtime.endpoint_profile = socket
            .as_ref()
            .map(|p| crate::runtime::EndpointProfileId(p.to_string_lossy().into_owned()));
        self.modality_socket = socket;
    }

    pub fn configure_modality_remote(&mut self, remote: bool) {
        self.modality_remote = remote;
    }

    async fn begin_modality(&mut self) {
        let candidates = crate::modality::ModalityResolver::discover(&self.cache)
            .into_iter()
            .filter(|candidate| self.scopes.allows_node(candidate.owner))
            .filter(|candidate| {
                self.content
                    .catalog()
                    .owning_root(candidate.owner)
                    .and_then(|root| self.content.catalog().get(root))
                    .is_none_or(|model| {
                        model.scope_class != crate::content::ContentScopeClass::BackgroundSecondary
                    })
            })
            .collect();
        let pending = self.modality_task.is_some();
        if !pending && self.modality_socket.is_some() {
            self.runtime
                .set_endpoint(crate::runtime::EndpointState::Connecting);
        }
        let capabilities = if pending {
            None
        } else if let Some(socket) = self.modality_socket.clone() {
            tokio::task::spawn_blocking(move || crate::modality::wire::capabilities(&socket))
                .await
                .ok()
                .and_then(Result::ok)
        } else {
            None
        };
        if !pending {
            self.runtime.set_endpoint(if capabilities.is_some() {
                crate::runtime::EndpointState::Available
            } else if self.modality_socket.is_some() {
                crate::runtime::EndpointState::Disconnected
            } else {
                crate::runtime::EndpointState::Unavailable
            });
        }
        self.modality_view = Some(super::modality_view::ModalityView {
            remote: self.modality_remote,
            transfer_progress: self.modality_progress.clone(),
            file_input: None,
            candidates,
            selected: 0,
            resolved: None,
            capabilities,
        });
        self.resolve_selected_modality().await;
    }

    fn send_explicit_modality_file(&mut self, path: String) {
        if self.modality_task.is_some() || self.capture_task.is_some() {
            self.status = "A resource operation is already pending".into();
            return;
        }
        let Some(socket) = self.modality_socket.clone() else {
            self.status = "No resource endpoint configured; use --modality-socket".into();
            return;
        };
        let path = std::path::PathBuf::from(path);
        if !path.is_absolute() {
            self.status = "Choose an absolute file path on this host".into();
            return;
        }
        let Some((mime, kind)) = crate::modality::file::file_type(&path) else {
            self.status =
                "Unsupported file type; choose a supported self-contained resource".into();
            return;
        };
        self.modality_cancel = Default::default();
        let cancel = self.modality_cancel.clone();
        self.modality_ticket = self
            .runtime
            .begin(
                crate::runtime::OperationKind::ArtifactTransfer,
                cancel.clone(),
            )
            .ok();
        if self.modality_ticket.is_none() {
            return;
        }
        let progress = std::sync::Arc::new(std::sync::Mutex::new(
            "Preparing file; x cancels".to_owned(),
        ));
        self.modality_progress = Some(progress.clone());
        if let Some(view) = &mut self.modality_view {
            view.transfer_progress = Some(progress.clone());
        }
        self.modality_task = Some(tokio::task::spawn_blocking(move || {
            match crate::modality::wire::capabilities(&socket) {
                Ok(caps) if caps.artifact_receive && caps.supports_mime(mime) => {}
                _ => return "Endpoint unavailable or no matching file handler".into(),
            }
            if cancel.is_cancelled() {
                return "File transfer cancelled".into();
            }
            let (descriptor, mut file) = match crate::modality::file::describe_file_cancellable(
                &path,
                mime.into(),
                kind,
                &cancel,
            ) {
                Ok(source) => source,
                Err(_) if cancel.is_cancelled() => return "File preparation cancelled".into(),
                Err(_) => {
                    return "Cannot prepare file: regular readable file up to 512 MiB required"
                        .into();
                }
            };
            if let Ok(mut state) = progress.lock() {
                *state = "Awaiting endpoint approval; x cancels".into();
            }
            match crate::modality::wire::send_artifact_with_progress(
                &socket,
                descriptor,
                &mut file,
                &cancel,
                |sent, total| {
                    if let Ok(mut state) = progress.lock() {
                        *state = if sent == total {
                            format!(
                                "Sent {sent}/{total} bytes; awaiting integrity check and handler"
                            )
                        } else {
                            format!("Transferring {sent}/{total} bytes; x cancels")
                        };
                    }
                },
            ) {
                Ok((crate::modality::wire::Response::Opened { artifact_bytes, .. }, _)) => format!(
                    "Endpoint handler accepted user-selected file ({artifact_bytes} bytes); GUI unchanged"
                ),
                _ if cancel.is_cancelled() => {
                    "File transfer cancelled; no completion confirmed".into()
                }
                Ok((crate::modality::wire::Response::Failed { reason, .. }, _)) => {
                    crate::modality::wire::user_failure_message(&reason).into()
                }
                _ => "File transfer or endpoint failed; no completion confirmed".into(),
            }
        }));
        self.status =
            "Preparing file / awaiting endpoint approval / transferring; x cancels".into();
    }

    async fn resolve_selected_modality(&mut self) {
        let Some(view) = &self.modality_view else {
            return;
        };
        let Some(candidate) = view.candidates.get(view.selected).cloned() else {
            return;
        };
        let mut modality =
            crate::modality::runtime::resolve_accessibility(&self.backend, &candidate).await;
        let Some(view) = &mut self.modality_view else {
            return;
        };
        modality.negotiate(view.capabilities.as_ref());
        view.resolved = Some(modality);
        self.status = "Resolved from accessibility metadata only; no GUI action invoked".to_owned();
    }

    fn handoff_selected_modality(&mut self) {
        if self.modality_remote {
            self.status = "Remote endpoint: f sends file bytes; references require local access and are disabled".into();
            return;
        }
        if self.modality_task.is_some() {
            self.status = "A local handoff is already pending approval".to_owned();
            return;
        }
        let Some(view) = &self.modality_view else {
            return;
        };
        let Some(modality) = view.resolved.clone() else {
            return;
        };
        let valid_target = view.candidates.get(view.selected).is_some_and(|candidate| {
            self.cache
                .node(candidate.owner)
                .is_some_and(|node| node.backend_locator == candidate.locator)
                && self.scopes.allows_node(candidate.owner)
        });
        if !valid_target {
            self.status =
                "Resource control was replaced or left active scope; reopen F4".to_owned();
            return;
        }
        if !modality.capabilities.reference_handoff {
            self.status = match &modality.resolution {
                crate::modality::ModalityResource::ReferencedResource(resource) => format!(
                    "Headless reference: {:?}; payload_bytes=0",
                    crate::modality::redact_reference(&resource.reference)
                ),
                _ => "No reference Open available; m explicitly materializes an unresolved Image"
                    .into(),
            };
            return;
        }
        let Some(socket) = self.modality_socket.clone() else {
            return;
        };
        let crate::modality::ModalityResolution::ReferencedResource(resource) = modality.resolution
        else {
            return;
        };
        self.modality_cancel = Default::default();
        let cancel = self.modality_cancel.clone();
        self.modality_ticket = self
            .runtime
            .begin(
                crate::runtime::OperationKind::ReferenceHandoff,
                cancel.clone(),
            )
            .ok();
        if self.modality_ticket.is_none() {
            return;
        }
        self.modality_task = Some(tokio::task::spawn_blocking(move || {
            match crate::modality::wire::send_reference_cancellable(
                &socket,
                modality.kind,
                resource,
                &cancel,
            ) {
                Ok(crate::modality::wire::Response::Opened { artifact_bytes, .. }) => format!(
                    "Local handler accepted resource; reference-only; artifact_bytes={artifact_bytes}"
                ),
                Ok(crate::modality::wire::Response::Failed { reason, .. }) => {
                    crate::modality::wire::user_failure_message(&reason).to_owned()
                }
                Ok(_) => "Unexpected local viewer response; no Open confirmed".to_owned(),
                Err(_) => "Local modality client unavailable; GUI unchanged".to_owned(),
            }
        }));
        self.status = "Awaiting user authorization in local broker; TUI remains usable".to_owned();
    }

    async fn materialize_selected_modality(&mut self) {
        use crate::modality::{acquisition::ModalityMetrics, materialize::ArtifactMaterializer};
        if self.capture_task.is_some() || self.modality_task.is_some() {
            self.status = "A modality operation is already pending".into();
            return;
        }
        let Some(candidate) = self
            .modality_view
            .as_ref()
            .and_then(|v| v.candidates.get(v.selected))
            .cloned()
        else {
            return;
        };
        if !self.scopes.allows_node(candidate.owner)
            || !self
                .cache
                .node(candidate.owner)
                .is_some_and(|n| n.backend_locator == candidate.locator)
        {
            self.status = "Visual control changed; reopen F4".into();
            return;
        }
        self.materialized_artifacts.retain(|a| !a.expired());
        if self.materialized_artifacts.len() >= 8 {
            self.status = "Session artifact limit reached; wait for expiry or restart TUI".into();
            return;
        }
        // Resolve again to prefer any newly available reference over capture.
        let mut modality =
            crate::modality::runtime::resolve_accessibility(&self.backend, &candidate).await;
        if let crate::modality::ModalityResource::ReferencedResource(resource) =
            &modality.resolution
        {
            self.status = format!(
                "Reference {:?}; payload_bytes=0; no capture",
                crate::modality::redact_reference(&resource.reference)
            );
            return;
        }
        self.modality_cancel = Default::default();
        let cancel = self.modality_cancel.clone();
        self.capture_ticket = self
            .runtime
            .begin(
                crate::runtime::OperationKind::SnapshotAcquisition,
                cancel.clone(),
            )
            .ok();
        if self.capture_ticket.is_none() {
            return;
        }
        let artifact_owner = self
            .capture_ticket
            .as_ref()
            .map(|ticket| (ticket.session_id(), ticket.operation_id()));
        let backend = self.backend.clone();
        self.capture_task = Some(tokio::spawn(async move {
            let mut metrics = ModalityMetrics::default();
            let (snapshot, bytes) = crate::modality::runtime::acquire_snapshot(
                &backend,
                &candidate,
                &modality.resolution,
                std::sync::Arc::new(crate::backend::static_visual::HostStaticVisualProvider),
                cancel.clone(),
                &mut metrics,
            )
            .await
            .map_err(|_| crate::runtime::RuntimeError::ResourceUnavailable)?;
            let artifact = ArtifactMaterializer::materialize_owned(
                snapshot.descriptor.clone(),
                &bytes[..],
                Some((snapshot.region, snapshot.quality)),
                Duration::from_secs(300),
                true,
                &cancel,
                artifact_owner,
            )
            .map_err(|_| crate::runtime::RuntimeError::ResourceUnavailable)?;
            if cancel.is_cancelled() {
                return Err(crate::runtime::RuntimeError::Cancelled);
            }
            metrics.headless_materialization = 1;
            modality.resolution = crate::modality::ModalityResource::RenderedSnapshot(snapshot);
            tracing::debug!(?metrics, "explicit static modality request");
            Ok(CaptureCompletion {
                candidate,
                modality,
                artifact,
            })
        }));
        self.status = "Acquiring one explicit static frame; TUI remains usable".into();
    }

    fn open_materialized_same_host(&mut self) {
        if self.modality_remote {
            self.status =
                "Remote endpoint: same-host opening unavailable; use f to send a file".into();
            return;
        }
        if self.modality_task.is_some() {
            self.status = "A handoff is already pending".into();
            return;
        }
        let Some(socket) = self.modality_socket.clone() else {
            self.status = "Headless: artifact remains on this host; no endpoint required".into();
            return;
        };
        let Some(crate::modality::ExternalModality {
            resolution: crate::modality::ModalityResource::RenderedSnapshot(snapshot),
            ..
        }) = self
            .modality_view
            .as_ref()
            .and_then(|v| v.resolved.as_ref())
        else {
            return;
        };
        let Some(artifact) = self
            .materialized_artifacts
            .iter()
            .rev()
            .find(|a| !a.expired() && a.metadata.descriptor.hash == snapshot.descriptor.hash)
        else {
            self.status = "Artifact expired; explicitly materialize again".into();
            return;
        };
        let resource = crate::modality::runtime::materialized_reference(artifact);
        #[cfg(debug_assertions)]
        let test_transfer = std::env::var_os("GUI2TUI_TEST_TRANSFER_PROGRESS").map(|progress| {
            (
                artifact.path(),
                artifact.metadata.descriptor.clone(),
                std::path::PathBuf::from(progress),
            )
        });
        self.modality_cancel = Default::default();
        let cancel = self.modality_cancel.clone();
        self.modality_ticket = self
            .runtime
            .begin(
                crate::runtime::OperationKind::ReferenceHandoff,
                cancel.clone(),
            )
            .ok();
        if self.modality_ticket.is_none() {
            return;
        }
        self.modality_task = Some(tokio::task::spawn_blocking(move || {
            // Debug-only pacing of the existing artifact protocol, for a real
            // TUI/broker crash test. Production same-host handoff stays zero-copy.
            #[cfg(debug_assertions)]
            if let Some((path, descriptor, progress)) = test_transfer {
                return match crate::modality::wire::debug_paced_artifact(
                    &socket, &path, descriptor, &progress, &cancel,
                ) {
                    Ok((crate::modality::wire::Response::Opened { .. }, _)) => {
                        "Test artifact viewer accepted RenderedSnapshot".into()
                    }
                    _ => {
                        "EndpointLost: artifact transfer failed; partial artifact not opened".into()
                    }
                };
            }
            match crate::modality::wire::send_reference_cancellable(
                &socket,
                crate::modality::ModalityKind::Image,
                resource,
                &cancel,
            ) {
                Ok(crate::modality::wire::Response::Opened {
                    artifact_bytes: 0, ..
                }) => "Same-host viewer accepted RenderedSnapshot; network_payload_bytes=0".into(),
                Ok(crate::modality::wire::Response::Failed { reason, .. }) => {
                    crate::modality::wire::user_failure_message(&reason).to_owned()
                }
                _ => "Same-host viewer unavailable; no pixels transported".into(),
            }
        }));
        self.status = "Awaiting same-host viewer authorization (local path only)".into();
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        backend: impl Into<DesktopBackend>,
        app_selector: String,
        inspect_options: InspectOptions,
        settle_delay: Duration,
        bootstrap_strategy: BootstrapStrategy,
        event_buffer_capacity: usize,
        presentation_mode: PresentationMode,
        spatial_layout: bool,
        initial_terminal_size: (u16, u16),
        external_text_handler_available: bool,
    ) -> Result<Self, BackendError> {
        let backend = backend.into();
        let applications = backend.applications().await?;
        let application =
            DesktopBackend::select_application(&applications, Some(&app_selector), None)?.clone();
        Self::new_selected(
            backend,
            application,
            inspect_options,
            settle_delay,
            bootstrap_strategy,
            event_buffer_capacity,
            presentation_mode,
            spatial_layout,
            initial_terminal_size,
            external_text_handler_available,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn new_selected(
        backend: impl Into<DesktopBackend>,
        application: ApplicationRef,
        inspect_options: InspectOptions,
        settle_delay: Duration,
        bootstrap_strategy: BootstrapStrategy,
        event_buffer_capacity: usize,
        presentation_mode: PresentationMode,
        spatial_layout: bool,
        initial_terminal_size: (u16, u16),
        external_text_handler_available: bool,
    ) -> Result<Self, BackendError> {
        let started = Instant::now();
        let backend = backend.into();
        let application_locator = application.backend_locator.clone();
        let mut event_subscription = backend
            .subscribe_events(&application, event_buffer_capacity)
            .await?;
        // Registration/cache-population signals precede the bootstrap boundary;
        // any subsequent event is buffered and replayed.
        // Registration is complete when subscribe_events returns. Yield once
        // so already-ready cache residency signals can enter the bounded
        // queue, but do not impose a fixed startup delay; later residency
        // echoes are replayed and filtered against the bootstrap baseline.
        tokio::task::yield_now().await;
        while event_subscription.try_recv().is_ok() {}
        let _ = event_subscription.take_resync();
        let bootstrap = backend
            .bootstrap_application(&application, inspect_options, bootstrap_strategy)
            .await?;
        let bootstrap_elapsed = started.elapsed();
        let mut cache = SemanticCache::from_snapshot(bootstrap.root)
            .map_err(|error| BackendError::SemanticCache(error.to_string()))?;
        let arena_elapsed = started.elapsed();
        enrich_relational_cache(&backend, &mut cache, presentation_mode).await?;
        let relations_elapsed = started.elapsed();
        // Qualify complete multiline editing before the bounded inline Surface
        // materialization probes the same Text interface.  A provider may
        // support the authoritative complete read while rejecting the
        // paragraph-oriented Reader probe; that reader result must not
        // quarantine an otherwise valid external-edit capability.
        qualify_complete_text_capabilities(&backend, &mut cache).await;
        let mut runtime = crate::runtime::RuntimeSession::default();
        let generation = runtime.open_application(application_locator.clone());
        let table_positions = collect_table_positions(
            &backend,
            &cache,
            &crate::modality::CancellationToken::default(),
        )
        .await?;
        let (document, scopes) = organize_live_document(
            &backend,
            &cache,
            document_identity(&runtime, cache.generation()),
            &table_positions,
            &crate::modality::CancellationToken::default(),
        )
        .await?;
        let mut content = ContentRuntime::from_shared(
            &cache,
            ContentCacheBudget::default(),
            document.content.for_human(&cache),
            &document.tables,
            &document.virtual_collections,
        );
        if spatial_layout {
            // The spatial main scene gets a small inline semantic viewport.
            // Reuse ContentRuntime's bounded reader substrate; this is not a
            // second extraction path and never reads unbounded document text.
            let roots: Vec<_> = content
                .catalog()
                .models()
                .filter(|model| model.scope_class == crate::content::ContentScopeClass::Primary)
                .filter_map(|model| {
                    model
                        .reading_order()
                        .first()
                        .copied()
                        .map(|id| (model.root, id))
                })
                .collect();
            let budget =
                inline_materialization_budget(initial_terminal_size.1.saturating_sub(3).max(1), 0);
            for (root, position) in roots {
                let _ = content
                    .materialize_viewport(&backend, &cache, root, position, budget)
                    .await;
            }
        }
        let content_elapsed = started.elapsed();
        let (mut scene, scopes, mut commands, choices) = build_document_view(
            &cache,
            presentation_mode,
            content.catalog(),
            &document,
            &scopes,
        )?;
        tracing::debug!(
            bootstrap_ms = bootstrap_elapsed.as_secs_f64() * 1000.0,
            arena_ms = (arena_elapsed - bootstrap_elapsed).as_secs_f64() * 1000.0,
            relations_ms = (relations_elapsed - arena_elapsed).as_secs_f64() * 1000.0,
            content_ms = (content_elapsed - relations_elapsed).as_secs_f64() * 1000.0,
            scene_ms = (started.elapsed() - content_elapsed).as_secs_f64() * 1000.0,
            "initial semantic TUI pipeline breakdown"
        );
        let snapshot_ms = started.elapsed().as_millis();
        if let Some(reason) = bootstrap.metrics.fallback_reason.as_deref() {
            tracing::debug!(
                bootstrap_strategy = %bootstrap.metrics.strategy,
                fallback_reason = reason,
                "semantic bootstrap used correctness fallback"
            );
        }
        let mut capability_graph =
            CapabilityGraph::new(runtime.id.clone(), generation, &cache, &scopes);
        apply_human_capability_projection(&mut scene, &mut commands, &mut capability_graph);
        let mut focus = FocusModel::default();
        focus.reconcile(&scene, None);
        let spatial = if spatial_layout {
            build_spatial_layout(&backend, &cache, &content, runtime.generation(), &document).await
        } else {
            None
        };
        let (mut layout_analysis, spatial_evidence) = spatial
            .map(|(analysis, evidence)| (Some(analysis), Some(evidence)))
            .unwrap_or((None, None));
        if let Some(layout) = layout_analysis.as_mut() {
            refine_layout_demands_from_scene(layout, &scene);
        }
        let active_region = layout_analysis.as_ref().and_then(|layout| {
            // Start in the pane that owns the actual TUI focus, so a narrow
            // terminal does not display a different pane and hide that focus.
            focus
                .current()
                .and_then(|id| scene.element(id))
                .and_then(|focused| {
                    layout.plan.regions.iter().find(|region| {
                        focused
                            .sources
                            .iter()
                            .any(|source| region.presentation.source_nodes.contains(source))
                    })
                })
                .map(|region| region.id)
                .or_else(|| default_active_region(layout))
        });
        let inline_materialized_extent = if spatial_layout {
            inline_materialization_budget(initial_terminal_size.1.saturating_sub(3).max(1), 0)
                .visible_blocks
        } else {
            0
        };
        let scene_cache_generation = cache.generation();
        let event_stream_available = event_subscription.producer_owned();
        let mut application = Self {
            capture_task: None,
            capture_ticket: None,
            runtime,
            modality_ticket: None,
            runtime_status_visible: false,
            changes: super::changes::Changes::default(),
            help_visible: None,
            help_scroll: 0,
            modality_socket: None,
            modality_remote: false,
            modality_view: None,
            modality_task: None,
            modality_progress: None,
            modality_cancel: Default::default(),
            materialized_artifacts: Vec::new(),
            backend,
            native_input: NativeInputDelivery::default(),
            application_locator,
            inspect_options,
            settle_delay,
            cache,
            capability_graph,
            event_subscription,
            event_stream_available,
            presentation_mode,
            spatial_layout,
            layout_analysis,
            spatial_evidence,
            canvas: None,
            canvas_stamp: None,
            active_region,
            inline_materialized_extent,
            scene,
            scene_cache_generation,
            scopes,
            commands,
            choices,
            recent_commands: HashMap::new(),
            scope_focus_history: HashMap::new(),
            focus,
            viewport: Viewport::default(),
            inline_scroll: Viewport::default(),
            inline_viewport: None,
            viewport_height: initial_terminal_size.1.saturating_sub(3).max(1),
            viewport_width: initial_terminal_size.0.saturating_sub(2).max(1),
            hit_map: HitMap::default(),
            status: format!(
                "Loaded {} semantic nodes via {} in {snapshot_ms} ms",
                bootstrap.metrics.node_count, bootstrap.metrics.strategy
            ),
            application_available: true,
            backend_available: true,
            application_locked: false,
            external_text_handler_available,
            edit_session: None,
            refresh_cancel: crate::modality::CancellationToken::default(),
            external_text_requested: false,
            external_text_target: None,
            command_palette: None,
            #[cfg(feature = "agent")]
            published_directory: None,
            choice_overlay: None,
            content,
            document,
            decision_annotation_mode: Default::default(),
            content_view: None,
            content_return: None,
            reader_stale_fallbacks: 0,
        };
        application.changes.update(&application.document);
        application.reconcile_active_region();
        if let Some(EventDelivery::ResyncRequired { dropped }) =
            application.event_subscription.take_resync()
        {
            application.resynchronize_after_overflow(dropped).await;
        } else {
            let mut buffered = Vec::new();
            while let Ok(event) = application.event_subscription.try_recv() {
                buffered.push(event);
            }
            if !buffered.is_empty() {
                application
                    .apply_event_batch(buffered, Some("Replayed bootstrap events".to_owned()))
                    .await;
            }
        }
        Ok(application)
    }

    fn region_focus_candidates(&self) -> Vec<SpatialRegionId> {
        let Some(layout) = self.layout_analysis.as_ref() else {
            return Vec::new();
        };
        region_focus_order(&layout.plan, &self.scene)
    }

    fn region_navigator(&self) -> Option<RegionNavigator> {
        self.layout_analysis
            .as_ref()
            .map(|layout| RegionNavigator::derive(&layout.plan, &self.scene))
    }

    fn reconcile_active_region(&mut self) {
        let candidates = self.region_focus_candidates();
        if !self
            .active_region
            .is_some_and(|active| candidates.contains(&active))
        {
            self.active_region = self
                .layout_analysis
                .as_ref()
                .and_then(default_active_region)
                .filter(|active| candidates.contains(active))
                .or_else(|| candidates.first().copied());
        }
    }

    fn cycle_region(&mut self, reverse: bool) {
        let Some(navigator) = self.region_navigator() else {
            return;
        };
        let Some(next) = navigator.cycle_major(self.active_region, reverse) else {
            return;
        };
        self.activate_region(next);
    }

    fn cycle_subregion(&mut self, reverse: bool) {
        let Some(navigator) = self.region_navigator() else {
            return;
        };
        let Some(next) = navigator.cycle_subregion(self.active_region, reverse) else {
            return;
        };
        self.activate_region(next);
    }

    fn activate_region(&mut self, region_id: SpatialRegionId) {
        self.active_region = Some(region_id);
        self.viewport.offset = 0;
        self.inline_scroll.offset = 0;
        let _ = self.focus_within_active_region(false);
        if let Some(region) = self.layout_analysis.as_ref().and_then(|layout| {
            layout
                .plan
                .regions
                .iter()
                .find(|region| Some(region.id) == self.active_region)
        }) {
            self.status = format!("Region: {}", region.presentation.title);
        }
    }

    /// Tab order on the canvas follows visual reading order across blocks.
    fn cycle_canvas_focus(&mut self, reverse: bool) {
        let Some(order) = self.canvas_order().filter(|order| !order.is_empty()) else {
            return;
        };
        let current = self
            .focus
            .current()
            .and_then(|id| order.iter().position(|candidate| *candidate == id));
        let next = match (current, reverse) {
            (Some(0), true) | (None, true) => order.len() - 1,
            (Some(index), true) => index - 1,
            (Some(index), false) => (index + 1) % order.len(),
            (None, false) => 0,
        };
        self.focus.set(&self.scene, order[next]);
    }

    /// F6 moves to the first control of the next canvas block.
    fn cycle_canvas_block(&mut self, reverse: bool) {
        let Some(canvas) = self.canvas.as_ref() else {
            return;
        };
        let entries = canvas.block_entries(&self.scene);
        if entries.is_empty() {
            return;
        }
        let current = self
            .focus
            .current()
            .and_then(|id| canvas.block_of(id))
            .and_then(|block| entries.iter().position(|(index, _)| *index == block));
        let next = match (current, reverse) {
            (Some(0), true) | (None, true) => entries.len() - 1,
            (Some(index), true) => index - 1,
            (Some(index), false) => (index + 1) % entries.len(),
            (None, false) => 0,
        };
        let target = entries[next].1;
        self.focus.set(&self.scene, target);
    }

    /// Arrow keys move focus to the nearest rendered control on screen.
    fn move_canvas_focus(&mut self, direction: super::hit_test::Direction) -> bool {
        let Some(current) = self.focus.current() else {
            return false;
        };
        match self.hit_map.neighbor(current, direction) {
            Some(target) => self.focus.set(&self.scene, target),
            None => false,
        }
    }

    fn focus_within_active_region(&mut self, reverse: bool) -> bool {
        let Some(active) = self.active_region else {
            return false;
        };
        let Some(region) = self.layout_analysis.as_ref().and_then(|layout| {
            layout
                .plan
                .regions
                .iter()
                .find(|region| region.id == active)
        }) else {
            return false;
        };
        let ids = self
            .scene
            .elements
            .iter()
            .filter(|element| {
                element.is_focusable()
                    && element
                        .sources
                        .iter()
                        .any(|source| region.presentation.source_nodes.contains(source))
            })
            .map(|element| element.id)
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return false;
        }
        let current = self
            .focus
            .current()
            .and_then(|id| ids.iter().position(|candidate| *candidate == id));
        let next = if reverse {
            current.map_or(ids.len() - 1, |index| {
                if index == 0 { ids.len() - 1 } else { index - 1 }
            })
        } else {
            current.map_or(0, |index| (index + 1) % ids.len())
        };
        self.focus.set(&self.scene, ids[next])
    }

    /// The content root of the first document the canvas hosts.
    fn canvas_document_root(&self) -> Option<RuntimeNodeId> {
        let canvas = self.canvas.as_ref()?;
        canvas
            .blocks
            .iter()
            .flat_map(|block| block.lines.iter().flatten())
            .filter_map(|id| self.scene.element(*id))
            .filter(|element| matches!(element.kind, SceneElementKind::DocumentSummary { .. }))
            .flat_map(|element| element.sources.iter().copied())
            .find(|source| self.content.model(*source).is_some())
    }

    fn inline_content(&self, layout: &LayoutAnalysis) -> Option<InlineContentRender> {
        if let Some(root) = self.canvas_document_root()
            && let Some(inline) = self.inline_content_for_root(root)
        {
            return Some(inline);
        }
        let primary =
            layout.plan.regions.iter().find(|region| {
                region.kind == crate::transcompile::SpatialRegionKind::PrimaryContent
            })?;
        if primary.presentation.kind
            == crate::transcompile::RegionPresentationKind::GraphicalPlaceholder
        {
            return Some(InlineContentRender {
                root: None,
                title: primary.presentation.title.clone(),
                lines: vec![
                    "[fidelity-required content]".into(),
                    "[View / Materialize]".into(),
                ],
                scroll_offset: self.inline_scroll_offset(),
                partial: false,
            });
        }
        if primary.presentation.kind != crate::transcompile::RegionPresentationKind::InlineContent {
            return None;
        }
        let root = primary
            .presentation
            .source_nodes
            .iter()
            .find_map(|id| self.content.model(*id).map(|_| *id));
        root.and_then(|root| self.inline_content_for_root(root))
    }

    fn inline_content_for_root(&self, root: RuntimeNodeId) -> Option<InlineContentRender> {
        {
            let model = self.content.model(root)?;
            let (preview_order, excerpt) = surface_preview_order(model, &self.cache);
            let mut lines = vec![if excerpt {
                "Reading excerpt · Enter: Reader · F6: controls".into()
            } else {
                "Content preview · Enter: Reader · F6: controls".into()
            }];
            // Surface is a bounded structural/contextual projection. Reader
            // owns the complete reading stream and its progressive materializer;
            // a large document must not expand the normal application scene.
            const SURFACE_CONTENT_PREVIEW_LINES: usize = 96;
            let row_budget = usize::from(self.viewport_height)
                .saturating_mul(3)
                .saturating_add(usize::from(self.inline_scroll_offset()))
                .clamp(24, SURFACE_CONTENT_PREVIEW_LINES);
            for id in preview_order {
                if lines.len() >= row_budget {
                    break;
                }
                let Some(block) = model.block(id) else {
                    continue;
                };
                if matches!(
                    block.kind,
                    crate::content::ContentBlockKind::Group
                        | crate::content::ContentBlockKind::Landmark
                        | crate::content::ContentBlockKind::List
                ) {
                    continue;
                }
                let text = self
                    .content
                    .displayed_block_text(root, block.id)
                    .filter(|text| {
                        text != "[text unavailable through the application's accessibility interface]"
                    })
                    .or_else(|| {
                        self.cache
                            .node(block.source)
                            .filter(|node| {
                                node.text_input_kind
                                    != Some(crate::semantic::TextInputKind::Password)
                            })
                            .and_then(|node| node.value.clone())
                    })
                    .unwrap_or_else(|| {
                        "[text unavailable through the application's accessibility interface]"
                            .to_owned()
                    });
                if !crate::transcompile::presentation::has_display_text(&text) {
                    continue;
                }
                // Object references are not missing words that we can guess.
                // Related child blocks remain available in the full Reader.
                let text = text.replace('\u{fffc}', "[object]");
                let prefix = match block.kind {
                    crate::content::ContentBlockKind::Heading { .. } => "# ",
                    crate::content::ContentBlockKind::Link => "[Link] ",
                    crate::content::ContentBlockKind::ListItem => "• ",
                    crate::content::ContentBlockKind::OpaqueContent(_) => "[Media] ",
                    _ => "",
                };
                let mut first = true;
                for logical_line in text.lines().take(row_budget - lines.len()) {
                    lines.push(if first {
                        format!("{prefix}{logical_line}")
                    } else {
                        logical_line.to_owned()
                    });
                    first = false;
                }
            }
            if lines.is_empty() {
                lines.push("[semantic content exposed; no realized blocks]".into());
            }
            let lines = compress_degradation_lines(lines);
            Some(InlineContentRender {
                root: Some(root),
                title: model
                    .metadata
                    .title
                    .clone()
                    .unwrap_or_else(|| "Document".into()),
                lines,
                scroll_offset: self.inline_scroll_offset(),
                partial: model.completeness != ContentCompleteness::Complete,
            })
        }
    }

    pub fn configure_decision_annotations(
        &mut self,
        mode: crate::transcompile::document::annotations::AnnotationMode,
    ) {
        self.decision_annotation_mode = mode;
        crate::transcompile::document::annotations::apply(&mut self.document, mode);
    }

    async fn rebuild_logical_document(&mut self) -> Result<(), BackendError> {
        let table_positions =
            collect_table_positions(&self.backend, &self.cache, &self.refresh_cancel).await?;
        let (mut document, scopes) = organize_live_document(
            &self.backend,
            &self.cache,
            document_identity(&self.runtime, self.cache.generation()),
            &table_positions,
            &self.refresh_cancel,
        )
        .await?;
        crate::transcompile::document::annotations::apply(
            &mut document,
            self.decision_annotation_mode,
        );
        self.content.adopt_document(
            &self.cache,
            &document.content,
            &document.tables,
            &document.virtual_collections,
        );
        self.changes.update(&document);
        self.document = document;
        self.scopes = scopes;
        Ok(())
    }

    /// Materialize the Human terminal projection only when a Human consumer
    /// asks for it. Agent-only observation never needs to build a fake window.
    fn project_document_if_needed(&mut self) {
        if self.scene_cache_generation == self.cache.generation() || !self.is_available() {
            return;
        }
        let previous = self
            .focus
            .current()
            .and_then(|id| self.scene.element(id))
            .and_then(|e| e.binding.as_ref())
            .map(|b| (b.runtime_id, b.backend_locator.clone()));
        let Ok((mut scene, scopes, mut commands, choices)) = build_document_view(
            &self.cache,
            self.presentation_mode,
            self.content.catalog(),
            &self.document,
            &self.scopes,
        ) else {
            return;
        };
        self.refresh_capability_projection(&mut scene, &mut commands, &scopes);
        self.scene = scene;
        self.scene_cache_generation = self.cache.generation();
        self.commands = commands;
        self.choices = choices;
        self.refresh_public_action_palette();
        self.scopes = scopes;
        self.focus.reconcile_identity(
            &self.scene,
            previous.as_ref().map(|p| p.0),
            previous.as_ref().map(|p| &p.1),
        );
        self.replan_spatial_layout();
    }

    fn replan_spatial_layout(&mut self) {
        if !self.spatial_layout {
            return;
        }
        let (Some(generation), Some(evidence)) =
            (self.runtime.generation(), self.spatial_evidence.as_ref())
        else {
            self.layout_analysis = None;
            return;
        };
        if evidence.generation != generation {
            self.layout_analysis = None;
            return;
        }
        let Ok(tree) = self.cache.materialize_tree() else {
            self.layout_analysis = None;
            return;
        };
        let analysis = self.document.human_regions(&self.cache);
        let presentation = RegionPresentationContext::from_content_runtime(&self.content);
        let mut layout =
            infer_layout_with_presentations(&analysis, &tree, evidence, Some(&presentation));
        refine_layout_demands_from_scene(&mut layout, &self.scene);
        self.layout_analysis = Some(layout);
        self.reconcile_active_region();
    }

    async fn recollect_spatial_layout(&mut self) {
        if !self.spatial_layout {
            return;
        }
        let result = build_spatial_layout(
            &self.backend,
            &self.cache,
            &self.content,
            self.runtime.generation(),
            &self.document,
        )
        .await;
        if let Some((mut analysis, evidence)) = result {
            refine_layout_demands_from_scene(&mut analysis, &self.scene);
            self.layout_analysis = Some(analysis);
            self.spatial_evidence = Some(evidence);
            self.reconcile_active_region();
        } else {
            self.layout_analysis = None;
            self.spatial_evidence = None;
        }
    }

    pub fn render(&mut self, frame: &mut Frame<'_>) {
        self.project_document_if_needed();
        let started = Instant::now();
        self.render_current_frame(frame);
        tracing::debug!(
            target: "gui2tui::product",
            human_render_ms = started.elapsed().as_secs_f64() * 1000.0,
            "Human terminal rendering"
        );
    }

    /// Recompose the geometric canvas only when the scene or the geometric
    /// evidence changed. Composition is presentation-only.
    fn refresh_canvas(&mut self) {
        let Some(evidence) = self
            .spatial_evidence
            .as_ref()
            .filter(|_| self.spatial_layout)
        else {
            self.canvas = None;
            self.canvas_stamp = None;
            return;
        };
        let stamp = super::canvas::canvas_stamp(&self.scene, evidence);
        if self.canvas_stamp == Some(stamp) {
            return;
        }
        self.canvas_stamp = Some(stamp);
        self.canvas = self
            .cache
            .materialize_tree()
            .ok()
            .and_then(|tree| super::canvas::compose(&self.scene, &tree, evidence));
    }

    /// Focusable elements in canvas reading order, if a canvas is shown.
    fn canvas_order(&self) -> Option<Vec<SceneElementId>> {
        self.canvas.as_ref().map(|canvas| canvas.order.clone())
    }

    fn render_current_frame(&mut self, frame: &mut Frame<'_>) {
        self.refresh_canvas();
        if self.changes.visible {
            self.hit_map = HitMap::default();
            self.changes.render(frame);
            return;
        }
        if let Some(context) = self.help_visible {
            use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
            frame.render_widget(
                Paragraph::new(format!("{}{}", context.text(), super::help::GLOBAL))
                    .wrap(Wrap { trim: true })
                    .scroll((self.help_scroll, 0))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title("GUI2TUI Help — Esc return"),
                    ),
                frame.area(),
            );
            return;
        }
        if self.runtime_status_visible {
            use ratatui::widgets::{Block, Borders, Paragraph};
            frame.render_widget(
                Paragraph::new(
                    serde_json::to_string_pretty(&self.runtime_status()).unwrap_or_default(),
                )
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title("Runtime status (contents-free) — F12/Esc return"),
                ),
                frame.area(),
            );
            return;
        }
        if !self.application_available || !self.backend_available {
            use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
            let message = if self.application_locked && self.backend_available {
                self.status.as_str()
            } else if self.application_locked {
                "Desktop accessibility service unavailable.\nF5: retry connection\nd: diagnostics\nq: quit"
            } else if !self.backend_available {
                "Desktop accessibility service unavailable.\nCached controls are read-only.\n\nF5: retry\nb: applications\nd: diagnostics\nq: quit"
            } else {
                self.status.as_str()
            };
            frame.render_widget(
                Paragraph::new(message).wrap(Wrap { trim: true }).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(if self.application_locked {
                            "Selected application unavailable"
                        } else {
                            "Application unavailable — F5 retry | b Apps | d Diagnose"
                        }),
                ),
                frame.area(),
            );
            return;
        }
        if let Some(view) = &self.modality_view {
            view.render(frame, &self.status);
            return;
        }
        let content_area = self.changes.content_area(frame.area());
        let main_controls = self.command_palette.is_none()
            && self.choice_overlay.is_none()
            && self.content_view.is_none()
            && self.edit_session.is_none();
        let context_height = if main_controls
            && self.canvas.is_none()
            && self.scene.elements.iter().any(|e| e.is_focusable())
        {
            (content_area.height / 3).min(10)
        } else {
            0
        };
        let workspace = ratatui::layout::Rect {
            height: content_area.height - context_height,
            ..content_area
        };
        self.viewport_height = workspace.height.saturating_sub(3).max(1);
        self.viewport_width = frame.area().width.max(1);
        if let Some(palette) = self.command_palette.as_mut() {
            let detail =
                super::renderer::palette_areas(super::renderer::main_content_area(frame.area()))[4];
            palette.set_detail_viewport(detail.width, detail.height.saturating_sub(1));
            let results =
                super::renderer::palette_areas(super::renderer::main_content_area(frame.area()))[3];
            palette.set_result_range(super::renderer::palette_result_range(
                results,
                palette.entries().len(),
                palette.selected(),
            ));
        }
        let palette = self.command_palette.as_ref().map(|palette| PaletteRender {
            query: palette.query(),
            entries: palette.entries(),
            selected: palette.selected(),
            all_scopes: palette.searches_all_scopes(),
            scope_switchable: palette.scope_switchable(),
            detail_scroll: palette.detail_scroll(),
            directory_previews: palette.directory_previews(),
            directory_path: palette
                .directory_active()
                .then(|| palette.directory_path_labels()),
        });
        let choice = self.choice_overlay.as_ref().map(|overlay| ChoiceRender {
            label: self
                .cache
                .node(overlay.choice().owner)
                .and_then(|node| node.name.as_deref())
                .unwrap_or("choice"),
            options: overlay.choice().options.options(),
            selected: overlay.selected(),
            partial: matches!(overlay.choice().options, ChoiceOptions::Partial(_)),
        });
        let content = self.content_view.as_ref().and_then(|view| {
            let model = self.content.model(view.root);
            if model.is_none() && view.mode != ContentViewMode::Table {
                return None;
            }
            let outline = model
                .into_iter()
                .flat_map(|model| {
                    model
                        .navigation
                        .headings
                        .iter()
                        .filter_map(|id| model.block(*id))
                })
                .map(|block| {
                    let level = match block.kind {
                        crate::content::ContentBlockKind::Heading { level } => level,
                        _ => None,
                    };
                    (
                        self.content
                            .displayed_block_text(view.root, block.id)
                            .unwrap_or_else(|| "Untitled heading".to_owned()),
                        level,
                    )
                })
                .collect();
            let structure_lines = if let Some(table) = &view.table {
                let mut lines = Vec::new();
                if table.completeness != crate::semantic::CollectionCompleteness::Complete {
                    lines.push("Partial table view — only realized cells are shown.".to_owned());
                }
                for cell in &table.cells {
                    let marker = if table.position.cell == Some(cell.source) {
                        ">"
                    } else {
                        " "
                    };
                    let selected = if cell.selected { "*" } else { " " };
                    if let (Some(row), Some(column)) = (cell.row, cell.column)
                        && (cell.position_source
                            == crate::content::TablePositionSource::PublicTableCell
                            || table.completeness
                                == crate::semantic::CollectionCompleteness::Complete)
                    {
                        lines.push(format!(
                            "{marker} {selected} r{} c{}  {}",
                            row + 1,
                            column + 1,
                            cell.label
                        ));
                    } else {
                        // Partial realized children do not establish complete
                        // row/column presentation. Backend TableCell positions
                        // remain the operation authority below the TUI layer.
                        lines.push(format!("{marker} {selected} {}", cell.label));
                    }
                }
                lines
            } else if let Some(collection) = &view.virtual_collection {
                let mut lines = Vec::new();
                if collection.completeness != crate::semantic::CollectionCompleteness::Complete {
                    lines.push(
                        "Partial collection — only currently exposed items are available."
                            .to_owned(),
                    );
                }
                lines.extend(collection.realized_items.iter().map(|id| {
                    let marker = if collection.current == Some(*id) {
                        ">"
                    } else {
                        " "
                    };
                    let selected = if collection.selected_items.contains(id) {
                        "*"
                    } else {
                        " "
                    };
                    let label = self
                        .cache
                        .node(*id)
                        .and_then(|node| node.name.as_deref())
                        .unwrap_or("[unnamed item]");
                    format!("{marker} {selected} {label}")
                }));
                lines
            } else {
                Vec::new()
            };
            let table_cell_activation = view
                .table
                .as_ref()
                .and_then(|table| table.position.cell)
                .and_then(|cell| self.cache.node(cell))
                .is_some_and(|cell| {
                    is_current_action_target(&cell.states)
                        && resolve_action(&cell.role, &cell.actions, UiIntent::Activate).is_ok()
                });
            Some(ContentRender {
                title: model
                    .and_then(|model| model.metadata.title.clone())
                    .or_else(|| {
                        self.cache
                            .node(view.root)
                            .and_then(|node| node.name.clone())
                    })
                    .unwrap_or_else(|| "Document".to_owned()),
                mode: view.mode,
                blocks: view.reader_blocks.clone(),
                reader_scroll: view.reader_scroll,
                outline,
                outline_selected: view.outline_selected,
                query: view.query.clone(),
                results: view.results.clone(),
                result_selected: view.result_selected,
                partial: model.map_or_else(
                    || {
                        view.table.as_ref().is_some_and(|table| {
                            table.completeness != crate::semantic::CollectionCompleteness::Complete
                        })
                    },
                    |model| model.completeness != ContentCompleteness::Complete,
                ),
                full_search: view
                    .full_search
                    .as_ref()
                    .map(|search| (search.state.clone(), search.progress)),
                structure_lines,
                table_row_selection: view.table.as_ref().is_some_and(|table| table.row_selection),
                table_cell_activation,
            })
        });
        let inline_content = self
            .layout_analysis
            .as_ref()
            .and_then(|layout| self.inline_content(layout));
        let status = format!("{} | F8 Changes ({})", self.status, self.changes.count());
        let rendered = render_in_area(
            frame,
            workspace,
            RenderContext {
                scene: &self.scene,
                interaction_scope: self.scopes.scope(self.scopes.active()),
                focused: self.focus.current(),
                scroll_offset: self.viewport.offset,
                status: &status,
                application_available: self.application_available,
                external_text_handler_available: self.external_text_handler_available,
                edit_session: self.edit_session.as_ref(),
                palette,
                choice,
                content,
                spatial: self.layout_analysis.as_ref().map(|analysis| &analysis.plan),
                active_region: self.active_region,
                inline_content,
                canvas: self.canvas.as_ref(),
            },
        );
        if let Some(inline) = &rendered.inline_viewport {
            self.inline_scroll.offset = inline.offset;
        }
        self.inline_viewport = rendered.inline_viewport;
        let regions = rendered.hit_regions;
        if context_height > 0 {
            let mut seen = std::collections::BTreeSet::new();
            let rows: Vec<_> = regions
                .iter()
                .filter(|hit| hit.interaction != HitInteraction::ReadOnly)
                .filter_map(|hit| {
                    let element = self.scene.element(hit.scene_id)?;
                    let target = element.binding.as_ref()?.runtime_id;
                    if !seen.insert(target) {
                        return None;
                    }
                    let context = self.document.operation_target_context(target)?;
                    Some((
                        element.id,
                        format!("{} #{target}", element.label()),
                        context,
                    ))
                })
                .collect();
            let capacity = usize::from(context_height);
            let focused = rows
                .iter()
                .position(|(id, _, _)| Some(*id) == self.focus.current());
            let start = focused.map_or(0, |index| (index + 1).saturating_sub(capacity));
            for (index, (_, label, context)) in rows.iter().skip(start).take(capacity).enumerate() {
                let y = workspace.bottom() + index as u16;
                let available = content_area
                    .width
                    .saturating_sub(ratatui::text::Line::from(context.as_str()).width() as u16 + 3);
                let label = super::renderer::clipped(label, available.max(content_area.width / 3));
                frame.render_widget(
                    ratatui::widgets::Paragraph::new(format!("{label} · {context}")),
                    ratatui::layout::Rect::new(content_area.x, y, content_area.width, 1),
                );
            }
        }
        self.hit_map.replace(regions);
        self.changes.render_inline(frame);
    }

    pub async fn handle_intent(&mut self, intent: UiIntent) -> bool {
        self.project_document_if_needed();
        if !self.application_available {
            return intent == UiIntent::Quit;
        }
        if !self.backend_available
            && !matches!(
                intent,
                UiIntent::Quit
                    | UiIntent::RegionNext
                    | UiIntent::RegionPrevious
                    | UiIntent::SubregionNext
                    | UiIntent::SubregionPrevious
                    | UiIntent::FocusNext
                    | UiIntent::FocusPrevious
                    | UiIntent::ScrollLines(_)
                    | UiIntent::ScrollPages(_)
            )
        {
            self.status = crate::runtime::RuntimeError::BackendUnavailable.to_string();
            return false;
        }
        match intent {
            UiIntent::Quit => return true,
            UiIntent::RegionNext if self.canvas.is_some() => self.cycle_canvas_block(false),
            UiIntent::RegionPrevious if self.canvas.is_some() => self.cycle_canvas_block(true),
            UiIntent::RegionNext => self.cycle_region(false),
            UiIntent::RegionPrevious => self.cycle_region(true),
            UiIntent::SubregionNext => self.cycle_subregion(false),
            UiIntent::SubregionPrevious => self.cycle_subregion(true),
            UiIntent::FocusNext if self.canvas.is_some() => {
                self.cycle_canvas_focus(false);
                self.ensure_focused_relations().await;
            }
            UiIntent::FocusPrevious if self.canvas.is_some() => {
                self.cycle_canvas_focus(true);
                self.ensure_focused_relations().await;
            }
            UiIntent::FocusNext => {
                if !self.focus_within_active_region(false) {
                    self.focus.next(&self.scene);
                }
                self.ensure_focus_visible();
                self.ensure_focused_relations().await;
            }
            UiIntent::FocusPrevious => {
                if !self.focus_within_active_region(true) {
                    self.focus.previous(&self.scene);
                }
                self.ensure_focus_visible();
                self.ensure_focused_relations().await;
            }
            UiIntent::Activate
            | UiIntent::Toggle
            | UiIntent::Select
            | UiIntent::Expand
            | UiIntent::Collapse
            | UiIntent::SwitchPage
            | UiIntent::OpenMenu
            | UiIntent::IncreaseValue
            | UiIntent::DecreaseValue => self.execute_focused(intent).await,
            UiIntent::BeginChoice => self.begin_choice(),
            UiIntent::ClosePopup => {
                self.status =
                    "Popup closing is resolved from its active interaction scope".to_owned()
            }
            UiIntent::BeginEdit => self.begin_edit().await,
            UiIntent::BeginExternalEdit => self.external_text_requested = true,
            UiIntent::CommitEdit => self.commit_edit(true).await,
            UiIntent::Submit => self.submit_focused_semantically().await,
            UiIntent::SendKeyEnter => self.send_raw_enter_to_focused().await,
            UiIntent::CancelEdit => self.cancel_edit(),
            UiIntent::OpenCommandPalette => {
                let palette = CommandPalette::new(
                    self.commands.clone(),
                    self.scopes.active(),
                    self.recent_commands.clone(),
                );
                self.status = format!("Command palette — {} commands", palette.entries().len());
                self.command_palette = Some(palette);
            }
            UiIntent::BeginRead => self.begin_read().await,
            UiIntent::OpenOutline => self.open_outline(),
            UiIntent::OpenContentSearch => self.open_content_search(),
            UiIntent::Refresh => {
                self.full_reload(Some("Forced full semantic snapshot".to_owned()))
                    .await;
            }
            UiIntent::ScrollLines(delta) => self.scroll_scene(delta, false),
            UiIntent::ScrollPages(pages) => self.scroll_scene(pages, true),
        }
        false
    }

    fn public_action_entries(
        &self,
    ) -> Vec<(
        RuntimeNodeId,
        BackendLocator,
        String,
        super::palette::PublicOperation,
    )> {
        public_action_entries_for_document(&self.document)
    }

    fn refresh_public_action_palette(&mut self) {
        if self
            .command_palette
            .as_ref()
            .is_some_and(|palette| palette.is_public_actions())
        {
            let old = self.command_palette.take().unwrap();
            let mut fresh = self.public_action_palette();
            fresh.restore_query_and_exact_selection(&old);
            self.command_palette = Some(fresh);
        }
    }

    /// One public-actions palette for Human F3 and experimental TUI tools.
    fn public_action_palette(&self) -> CommandPalette {
        let mut palette = CommandPalette::public_actions(
            self.commands.clone(),
            self.scopes.active(),
            self.public_action_entries(),
        );
        palette.set_target_titles(|id| {
            let node = self.cache.node(id)?;
            let shared = self.document.operation_label(id)?;
            let name = shared
                .display_label
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let role = match &node.role {
                SemanticRole::Unknown(native) => native.clone(),
                role => role.to_string(),
            };
            let mut title = if shared.origin
                == crate::transcompile::document::OperationLabelOrigin::RoleFallback
            {
                format!("{name} #{id}")
            } else {
                format!("[{role}] {name}")
            };
            if let Some(value) = self.document.control_value_hint(id) {
                title.push_str(&format!(" · {value}"));
            }
            Some(title)
        });
        palette.set_target_contexts(&self.document);
        palette.set_action_presentations(|id, operation| {
            self.document.action_presentation(id, operation)
        });
        palette.set_action_evidence(|locator, action| {
            self.changes.action_evidence(&locator.encode(), action)
        });
        palette.group_public_actions(|id| {
            self.cache
                .node(id)
                .is_some_and(|node| node.debug.atspi_role == "scroll bar")
        });
        if let Some(binding) = self
            .focus
            .current()
            .and_then(|id| self.scene.element(id))
            .and_then(|element| element.binding.as_ref())
            .filter(|binding| {
                self.cache.node(binding.runtime_id).is_some_and(|node| {
                    node.backend_locator == binding.backend_locator
                        && self.scopes.allows_node(node.runtime_id)
                        && !crate::transcompile::document::secret_source(
                            &self.cache,
                            node.runtime_id,
                        )
                })
            })
        {
            palette.prioritize_target(binding.runtime_id, &binding.backend_locator);
        }
        palette.configure_public_directory(&self.document, &self.cache, &self.scopes);
        palette
    }

    pub async fn handle_key_event(&mut self, key: KeyEvent) -> bool {
        self.project_document_if_needed();
        use crossterm::event::{KeyCode, KeyEventKind};
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if key.code == KeyCode::F(9) && key.modifiers.is_empty() {
            self.open_reader_shortcut().await;
            return false;
        }
        if key.code == KeyCode::Char('c')
            && key
                .modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL)
        {
            return true;
        }
        if self.changes.visible {
            if let Some(input) = self.changes.query_input.as_mut() {
                match key.code {
                    KeyCode::Esc => self.changes.query_input = None,
                    KeyCode::Enter => {
                        let query = input.trim().to_owned();
                        if !query.is_empty() {
                            self.changes.find_relations(&query, false);
                        }
                    }
                    KeyCode::Backspace => {
                        input.pop();
                    }
                    KeyCode::Char(c)
                        if !key
                            .modifiers
                            .contains(crossterm::event::KeyModifiers::CONTROL) =>
                    {
                        input.push(c)
                    }
                    _ => {}
                }
                return false;
            }
            match key.code {
                KeyCode::F(3) => {
                    self.changes.visible = false;
                    self.command_palette = Some(self.public_action_palette());
                }
                KeyCode::Char('/') => self.changes.query_input = Some(String::new()),
                KeyCode::Esc | KeyCode::F(8) => self.changes.visible = false,
                KeyCode::Down => self.changes.scroll_by(1),
                KeyCode::Up => self.changes.scroll_by(-1),
                KeyCode::PageDown => self.changes.scroll_by(10),
                KeyCode::PageUp => self.changes.scroll_by(-10),
                _ => {}
            }
            return false;
        }
        if self.help_visible.is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::F(1) | KeyCode::Char('?') => self.help_visible = None,
                KeyCode::Down => self.help_scroll = self.help_scroll.saturating_add(1).min(30),
                KeyCode::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
                _ => {}
            }
            return false;
        }
        let typing = self
            .modality_view
            .as_ref()
            .is_some_and(|view| view.file_input.is_some())
            || self.edit_session.is_some()
            || self.command_palette.is_some()
            || self
                .content_view
                .as_ref()
                .is_some_and(|view| view.mode == ContentViewMode::Search);
        if key.code == KeyCode::F(8)
            && self.edit_session.is_none()
            && self.modality_view.is_none()
            && self.choice_overlay.is_none()
            && !self.runtime_status_visible
        {
            self.changes.visible = true;
            self.changes.scroll = 0;
            return false;
        }
        if key.code == KeyCode::F(1) || (key.code == KeyCode::Char('?') && !typing) {
            use super::help::HelpContext as H;
            self.help_visible = Some(if !self.application_available || !self.backend_available {
                H::Unavailable
            } else if self.edit_session.is_some() {
                H::Edit
            } else if self.modality_view.is_some() {
                H::Modality
            } else if let Some(palette) = &self.command_palette {
                if palette.is_public_actions() {
                    H::PublicActions
                } else {
                    H::Command
                }
            } else if self.choice_overlay.is_some() {
                H::Choice
            } else if let Some(view) = &self.content_view {
                match view.mode {
                    ContentViewMode::Reader => H::Reader,
                    ContentViewMode::Outline => H::Outline,
                    ContentViewMode::Search => H::Search,
                    ContentViewMode::Table
                        if view.table.as_ref().is_some_and(|table| table.row_selection) =>
                    {
                        H::SelectableTable
                    }
                    ContentViewMode::Table => H::Table,
                    ContentViewMode::VirtualCollection => H::Collection,
                }
            } else {
                H::Scene
            });
            self.help_scroll = 0;
            return false;
        }
        if key.code == KeyCode::F(12) {
            self.runtime_status_visible = !self.runtime_status_visible;
            tracing::debug!(
                target: "gui2tui::product",
                status = %self.runtime_status(),
                "runtime status requested"
            );
            return false;
        }
        if self.runtime_status_visible {
            if key.code == KeyCode::Esc {
                self.runtime_status_visible = false;
            }
            return false;
        }
        if !self.backend_available {
            if key.code == KeyCode::F(5) {
                self.reconnect_backend().await;
            }
            return matches!(key.code, KeyCode::Char('q') | KeyCode::Esc);
        }
        if !self.application_available {
            if key.code == KeyCode::F(5) {
                self.status =
                    "Choose a current application with b or F5; the previous name is not recovery authority."
                        .into();
            }
            return matches!(key.code, KeyCode::Char('q') | KeyCode::Esc);
        }
        if self.modality_view.is_some() {
            if self.modality_view.as_ref().unwrap().file_input.is_some() {
                let input = self
                    .modality_view
                    .as_mut()
                    .unwrap()
                    .file_input
                    .as_mut()
                    .unwrap();
                match key.code {
                    KeyCode::Esc => self.modality_view.as_mut().unwrap().file_input = None,
                    KeyCode::Enter => {
                        let path = input.text().to_owned();
                        self.modality_view.as_mut().unwrap().file_input = None;
                        self.send_explicit_modality_file(path);
                    }
                    KeyCode::Char(c)
                        if !key
                            .modifiers
                            .contains(crossterm::event::KeyModifiers::CONTROL) =>
                    {
                        input.insert(c)
                    }
                    KeyCode::Backspace => input.backspace(),
                    KeyCode::Delete => input.delete(),
                    KeyCode::Left => input.move_left(),
                    KeyCode::Right => input.move_right(),
                    KeyCode::Home => input.home(),
                    KeyCode::End => input.end(),
                    _ => {}
                }
                return false;
            }

            match key.code {
                KeyCode::Char('f') => {
                    self.modality_view.as_mut().unwrap().file_input =
                        Some(super::edit::EditBuffer::new(String::new()));
                }
                KeyCode::Char('x') => {
                    self.modality_cancel.cancel();
                    self.status = "Resource cancellation requested".into();
                    if let Some(progress) = &self.modality_progress
                        && let Ok(mut state) = progress.lock()
                    {
                        *state = self.status.clone();
                    }
                }

                KeyCode::Esc => {
                    self.modality_view = None;
                    self.status = "Returned to the application".to_owned();
                }
                KeyCode::Up | KeyCode::Down => {
                    self.modality_view
                        .as_mut()
                        .unwrap()
                        .move_selection(if key.code == KeyCode::Up { -1 } else { 1 });
                    self.resolve_selected_modality().await;
                }
                KeyCode::Enter => self.handoff_selected_modality(),
                KeyCode::Char('m') => self.materialize_selected_modality().await,
                KeyCode::Char('o') => self.open_materialized_same_host(),
                _ => {}
            }
            return false;
        }
        if key.code == KeyCode::F(4)
            && self.edit_session.is_none()
            && self.choice_overlay.is_none()
            && self.command_palette.is_none()
        {
            self.begin_modality().await;
            return false;
        }
        if let Some(mut content_view) = self.content_view.take() {
            let command = content_view.handle_key(key);
            self.content_view = Some(content_view);
            self.handle_content_view_command(command).await;
            return false;
        }
        if key.code == crossterm::event::KeyCode::Esc
            && let Some(view) = self.content_return.take()
        {
            self.content_view = Some(view);
            self.status = "Returned to Reader semantic position".to_owned();
            self.refresh_content_view().await;
            return false;
        }
        if let Some(mut overlay) = self.choice_overlay.take() {
            match overlay.handle_key(key) {
                ChoiceOverlayOutcome::Continue => self.choice_overlay = Some(overlay),
                ChoiceOverlayOutcome::Cancel => {
                    self.restore_choice_owner(&overlay);
                    self.status = "Choice selection cancelled; GUI unchanged".to_owned();
                }
                ChoiceOverlayOutcome::Select(option) => {
                    self.execute_choice(&overlay, option).await;
                }
            }
            return false;
        }
        if key.code == crossterm::event::KeyCode::F(3)
            && self.edit_session.is_none()
            && self.command_palette.is_none()
        {
            self.command_palette = Some(self.public_action_palette());
            self.status = if self.cache.nodes().any(|n| !n.truncations.is_empty()) {
                "Public actions — partial tree; raise --max-nodes / --max-depth and refresh".into()
            } else {
                "Public actions — choose the exact named operation".into()
            };
            return false;
        }
        if let Some(mut palette) = self.command_palette.take() {
            match palette.handle_key(key) {
                PaletteOutcome::Continue => self.command_palette = Some(palette),
                PaletteOutcome::Close => self.status = "Command palette closed".to_owned(),
                PaletteOutcome::InvokeAction(runtime_id, locator, operation) => {
                    use crate::tui::palette::PublicOperation;
                    let authority = OperationAuthority::capture(
                        &self.runtime,
                        &self.application_locator,
                        runtime_id,
                        &locator,
                        &self.cache,
                        &self.scopes,
                    );
                    if let Ok(authority) = authority {
                        if authority
                            .validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
                            .is_err()
                        {
                            self.status = current_command_unavailable_status().into();
                        } else if operation == PublicOperation::EditRange
                            || operation == PublicOperation::ReadSelection
                        {
                            self.begin_text_range(
                                runtime_id,
                                locator,
                                operation == PublicOperation::ReadSelection,
                            )
                            .await;
                        } else if operation == PublicOperation::SetValue {
                            self.begin_value_parameter(runtime_id, locator).await;
                        } else if let PublicOperation::EditText { multiline } = operation {
                            if multiline {
                                let label = self
                                    .cache
                                    .node(runtime_id)
                                    .and_then(|node| node.name.clone())
                                    .unwrap_or_else(|| "Text".to_owned());
                                self.external_text_target =
                                    Some((runtime_id, locator.clone(), label));
                                self.external_text_requested = true;
                            } else {
                                if let Some(scene_id) = self.scene.scene_id_for_runtime(runtime_id)
                                {
                                    self.focus.set(&self.scene, scene_id);
                                }
                                self.begin_edit_target(runtime_id, locator).await;
                            }
                        } else if let PublicOperation::Action(name) = operation {
                            match self.backend.refresh_node(&locator, false).await {
                                Ok(fresh)
                                    if crate::tui::action::is_public_action_target(
                                        &fresh.states,
                                    ) && fresh
                                        .actions
                                        .iter()
                                        .filter(|a| a.name == name)
                                        .count()
                                        == 1 =>
                                {
                                    let action = fresh
                                        .actions
                                        .iter()
                                        .find(|a| a.name == name)
                                        .unwrap()
                                        .clone();
                                    self.invoke_action_with_transition(
                                        runtime_id,
                                        UiIntent::Activate,
                                        locator,
                                        action,
                                        name,
                                    )
                                    .await;
                                }
                                _ => self.status = "Public action no longer available".into(),
                            }
                        } else if let Ok(ticket) = self.runtime.begin(
                            crate::runtime::OperationKind::TransitionObservation,
                            crate::modality::CancellationToken::default(),
                        ) {
                            if !self.runtime.validates_ticket(&ticket)
                                || authority
                                    .validate_before_invocation(
                                        &self.runtime,
                                        &self.cache,
                                        &self.scopes,
                                    )
                                    .is_err()
                            {
                                self.runtime.complete(&ticket).ok();
                                self.status = current_command_unavailable_status().into();
                                return false;
                            }
                            let result = match operation {
                                PublicOperation::Selection { parent, selected } => {
                                    if self
                                        .cache
                                        .runtime_id(&parent)
                                        .is_some_and(|id| self.scopes.allows_node(id))
                                    {
                                        self.backend
                                            .set_child_selected(&parent, &locator, selected)
                                            .await
                                            .map(|outcome| match outcome {
                                                crate::backend::SelectionMembershipOutcome::AlreadySatisfied =>
                                                    "Selection already as requested; no write sent".to_owned(),
                                                crate::backend::SelectionMembershipOutcome::AcceptedAndConfirmed =>
                                                    "Selection membership confirmed".to_owned(),
                                            })
                                    } else {
                                        self.status = current_command_unavailable_status().into();
                                        self.runtime.complete(&ticket).ok();
                                        return false;
                                    }
                                }
                                PublicOperation::Value { increase } => {
                                    self.backend.adjust_value(&locator, increase).await.map(
                                        |value| {
                                            format!(
                                                "Value: {} → {} (requested {})",
                                                value.previous, value.resulting, value.requested
                                            )
                                        },
                                    )
                                }
                                PublicOperation::Action(_)
                                | PublicOperation::EditText { .. }
                                | PublicOperation::SetValue => {
                                    unreachable!()
                                }
                                PublicOperation::EditRange | PublicOperation::ReadSelection => {
                                    unreachable!()
                                }
                            };
                            if self.runtime.complete(&ticket).is_ok() {
                                let status = match result {
                                    Ok(status) => {
                                        format!("{status} · {}", self.receipt_target(runtime_id))
                                    }
                                    Err(error) => error.to_string(),
                                };
                                self.changes.receipts = vec![status.clone()];
                                self.full_reload(Some(status)).await;
                            }
                        }
                    } else {
                        self.status = current_command_unavailable_status().into();
                    }
                }
                PaletteOutcome::Execute(runtime_id, locator, intent) => {
                    if !self.commands.validates_current_target(
                        runtime_id,
                        &locator,
                        self.scopes
                            .scope_for_node(runtime_id)
                            .unwrap_or(self.scopes.active()),
                        intent,
                    ) || !self.scopes.allows_node(runtime_id)
                    {
                        self.status = current_command_unavailable_status().to_owned();
                    } else if let Some(scene_id) = self.scene.scene_id_for_runtime(runtime_id)
                        && self
                            .scene
                            .element(scene_id)
                            .and_then(|element| element.binding.as_ref())
                            .is_some_and(|binding| binding.backend_locator == locator)
                    {
                        self.focus.set(&self.scene, scene_id);
                        self.execute_focused(intent).await;
                    } else {
                        self.execute_cached_command(runtime_id, &locator, intent)
                            .await;
                    }
                }
            }
            return false;
        }
        if self.edit_session.is_some() {
            return match key_to_edit_command(key) {
                EditCommand::Insert(character) => {
                    self.edit_session.as_mut().unwrap().buffer.insert(character);
                    false
                }
                EditCommand::Left => {
                    self.edit_session.as_mut().unwrap().buffer.move_left();
                    false
                }
                EditCommand::Right => {
                    self.edit_session.as_mut().unwrap().buffer.move_right();
                    false
                }
                EditCommand::Home => {
                    self.edit_session.as_mut().unwrap().buffer.home();
                    false
                }
                EditCommand::End => {
                    self.edit_session.as_mut().unwrap().buffer.end();
                    false
                }
                EditCommand::Backspace => {
                    self.edit_session.as_mut().unwrap().buffer.backspace();
                    false
                }
                EditCommand::Delete => {
                    self.edit_session.as_mut().unwrap().buffer.delete();
                    false
                }
                EditCommand::CommitOnly => {
                    self.commit_edit(false).await;
                    false
                }
                EditCommand::Commit => self.handle_intent(UiIntent::CommitEdit).await,
                EditCommand::Cancel => self.handle_intent(UiIntent::CancelEdit).await,
                EditCommand::BlockedTab => {
                    self.status = "Commit or cancel editing first".to_owned();
                    false
                }
                EditCommand::Quit => true,
                EditCommand::Ignore => false,
            };
        }
        let focused_document = self
            .focus
            .current()
            .and_then(|id| self.scene.element(id))
            .is_some_and(|element| {
                matches!(element.kind, SceneElementKind::DocumentSummary { .. })
            });
        let focused_external_text = self
            .focus
            .current()
            .and_then(|id| self.scene.element(id))
            .and_then(|element| element.binding.as_ref())
            .and_then(|binding| self.cache.node(binding.runtime_id))
            .is_some_and(|node| {
                node.capabilities
                    .contains(&SemanticCapability::EditComplexText)
            });
        if focused_document || focused_external_text {
            match key.code {
                crossterm::event::KeyCode::Char('e')
                    if focused_document || focused_external_text =>
                {
                    self.handle_intent(UiIntent::BeginExternalEdit).await;
                    return false;
                }
                crossterm::event::KeyCode::Char('o') => {
                    self.begin_read().await;
                    self.open_outline();
                    return false;
                }
                crossterm::event::KeyCode::Char('/') => {
                    self.begin_read().await;
                    self.open_content_search();
                    return false;
                }
                _ => {}
            }
        }
        let focused_value_intent = match key.code {
            crossterm::event::KeyCode::Up
                if self
                    .focus
                    .current()
                    .and_then(|id| self.scene.element(id))
                    .is_some_and(|element| {
                        element.capability() == InteractionCapability::AdjustValue
                    }) =>
            {
                Some(UiIntent::IncreaseValue)
            }
            crossterm::event::KeyCode::Down
                if self
                    .focus
                    .current()
                    .and_then(|id| self.scene.element(id))
                    .is_some_and(|element| {
                        element.capability() == InteractionCapability::AdjustValue
                    }) =>
            {
                Some(UiIntent::DecreaseValue)
            }
            _ => None,
        };
        if focused_value_intent.is_none() && self.canvas.is_some() {
            use super::hit_test::Direction;
            let focused_document = self
                .focus
                .current()
                .and_then(|id| self.scene.element(id))
                .is_some_and(|element| {
                    matches!(element.kind, SceneElementKind::DocumentSummary { .. })
                });
            let direction = match key.code {
                crossterm::event::KeyCode::Left => Some(Direction::Left),
                crossterm::event::KeyCode::Right => Some(Direction::Right),
                crossterm::event::KeyCode::Up if !focused_document => Some(Direction::Up),
                crossterm::event::KeyCode::Down if !focused_document => Some(Direction::Down),
                _ => None,
            };
            if let Some(direction) = direction
                && key.modifiers.is_empty()
                && self.move_canvas_focus(direction)
            {
                self.ensure_focused_relations().await;
                return false;
            }
        }
        if let Some(mut intent) = focused_value_intent.or_else(|| key_to_intent(key)) {
            if intent == UiIntent::Activate
                && self
                    .focus
                    .current()
                    .and_then(|id| self.scene.element(id))
                    .is_some_and(|element| matches!(element.kind, SceneElementKind::Field { .. }))
            {
                intent = UiIntent::BeginEdit;
            } else if intent == UiIntent::Activate
                && self
                    .focus
                    .current()
                    .and_then(|id| self.scene.element(id))
                    .is_some_and(|element| {
                        matches!(element.kind, SceneElementKind::Selector { .. })
                    })
            {
                intent = UiIntent::BeginChoice;
            } else if intent == UiIntent::Activate
                && self
                    .focus
                    .current()
                    .and_then(|id| self.scene.element(id))
                    .is_some_and(|element| {
                        matches!(element.kind, SceneElementKind::DocumentSummary { .. })
                    })
            {
                intent = UiIntent::BeginRead;
            }
            self.handle_intent(intent).await
        } else {
            false
        }
    }

    pub async fn handle_mouse(&mut self, intent: MouseIntent) {
        self.project_document_if_needed();
        if !self.application_available
            || !self.backend_available
            || self.runtime_status_visible
            || self.changes.visible
            || self.help_visible.is_some()
        {
            return;
        }
        if self.modality_view.is_some() || self.command_palette.is_some() {
            return;
        }
        match intent {
            MouseIntent::Scroll(delta) => self.scroll_scene(delta, false),
            MouseIntent::Click { x, y } => {
                let Some(region) = self.hit_map.hit(x, y) else {
                    return;
                };
                if region.interaction == HitInteraction::ReadOnly {
                    return;
                }
                self.focus.set(&self.scene, region.scene_id);
                self.ensure_focus_visible();
                match region.interaction {
                    HitInteraction::Activate => {
                        let intent = self
                            .scene
                            .element(region.scene_id)
                            .map(intent_for_element)
                            .unwrap_or(UiIntent::Activate);
                        self.execute_focused(intent).await;
                    }
                    HitInteraction::Unavailable => self.report_unavailable(region.scene_id),
                    HitInteraction::Focus | HitInteraction::ReadOnly => {}
                }
            }
        }
    }

    async fn begin_read(&mut self) {
        let Some(scene_id) = self.focus.current() else {
            self.status = "No document summary is focused".to_owned();
            return;
        };
        let Some(element) = self.scene.element(scene_id) else {
            return;
        };
        let Some(binding) = element.binding.clone() else {
            return;
        };
        let root = binding.runtime_id;
        if binding.semantic_role == SemanticRole::Table
            && binding.capability == InteractionCapability::BrowseContent
        {
            self.begin_current_table(scene_id, binding).await;
            return;
        }
        self.begin_reader_root(root, Some(scene_id)).await;
    }

    async fn open_reader_shortcut(&mut self) {
        if !self.is_available() {
            self.status = "Reader is unavailable while the application is disconnected".into();
            return;
        }
        if self
            .content_view
            .as_ref()
            .is_some_and(|view| view.mode == ContentViewMode::Reader)
        {
            return;
        }
        if !self.accepts_application_selector_shortcut() {
            self.status = "Close the current panel before opening Reader".into();
            return;
        }
        let candidates = self.public_reader_candidates(true, |_, _| true);
        let root = match candidates.as_slice() {
            [] => {
                self.status = "No readable document is available in the current scope".into();
                return;
            }
            [(root, _)] => Some(*root),
            // An already displayed preview names an otherwise ambiguous public source.
            _ => self
                .inline_viewport
                .as_ref()
                .and_then(|preview| preview.root)
                .filter(|root| candidates.iter().any(|(candidate, _)| root == candidate)),
        };
        match root {
            Some(root) => {
                if let Err(error) = self.open_public_reader(root).await {
                    self.status = format!("Could not open Reader: {error}");
                }
            }
            None => {
                self.status =
                    "Several readable documents are available; focus a document first".into();
            }
        }
    }

    fn public_reader_candidates(
        &self,
        prefer_focused: bool,
        mut accept: impl FnMut(RuntimeNodeId, &str) -> bool,
    ) -> Vec<(RuntimeNodeId, String)> {
        let mut candidates = self
            .content
            .catalog()
            .models()
            .filter_map(|model| {
                let root = model.root;
                if !self.scopes.allows_node(root)
                    || crate::transcompile::document::secret_source(&self.cache, root)
                {
                    return None;
                }
                let label = self.document.content_label(root).0;
                accept(root, &label).then_some((root, label))
            })
            .collect::<Vec<_>>();
        candidates.sort_by_key(|(root, _)| *root);
        if prefer_focused
            && let Some(binding) = self
                .focus
                .current()
                .and_then(|id| self.scene.element(id))
                .and_then(|element| element.binding.as_ref())
            && candidates
                .iter()
                .any(|(root, _)| *root == binding.runtime_id)
        {
            candidates.retain(|(root, _)| *root == binding.runtime_id);
        }
        candidates
    }

    async fn open_public_reader(
        &mut self,
        root: RuntimeNodeId,
    ) -> Result<bool, crate::runtime::RuntimeError> {
        let ticket = self.runtime.begin(
            crate::runtime::OperationKind::SnapshotAcquisition,
            self.refresh_cancel.clone(),
        )?;
        self.command_palette = None;
        let opened = self.begin_reader_root(root, self.focus.current()).await;
        self.runtime.complete(&ticket)?;
        Ok(opened)
    }

    /// One read-only Reader entry for Human focus and explicit TUI source queries.
    async fn begin_reader_root(
        &mut self,
        root: RuntimeNodeId,
        restore_scene: Option<SceneElementId>,
    ) -> bool {
        if !self.scopes.allows_node(root)
            || crate::transcompile::document::secret_source(&self.cache, root)
        {
            self.status = "Reader source is outside the current public scope".into();
            return false;
        }
        let Some(model) = self.content.model(root) else {
            self.status = "Document content is no longer available".to_owned();
            return false;
        };
        let Some(position) = model.reading_order().first().copied() else {
            self.status = "Document exposes no readable semantic blocks".to_owned();
            return false;
        };
        self.content_view = Some(ContentViewState::new(
            root,
            position,
            restore_scene,
            Some(root),
        ));
        self.refresh_content_view().await;
        true
    }

    async fn begin_current_table(&mut self, restore_scene: SceneElementId, binding: SceneBinding) {
        let locator = binding.backend_locator.clone();
        let Some(current) = self.cache.node(binding.runtime_id) else {
            self.status = current_selection_unavailable_status().to_owned();
            return;
        };
        if current.backend_locator != locator
            || current.role != SemanticRole::Table
            || !self.scopes.allows_node(binding.runtime_id)
        {
            self.status = current_selection_unavailable_status().to_owned();
            return;
        }

        let fresh = match self
            .backend
            .refresh_subtree(&locator, self.inspect_options)
            .await
        {
            Ok(fresh) => fresh,
            Err(_) => {
                self.status = "Current Table content is no longer available".to_owned();
                return;
            }
        };
        if self.cache.replace_subtree(&locator, fresh).is_err() {
            self.status = "Current Table changed; choose it again".to_owned();
            return;
        }
        self.rebuild_view_preserving_focus().await;

        let Some(current_root) = self.cache.runtime_id(&locator) else {
            self.status = current_selection_unavailable_status().to_owned();
            return;
        };
        let Some(current) = self.cache.node(current_root) else {
            self.status = current_selection_unavailable_status().to_owned();
            return;
        };
        if current.role != SemanticRole::Table || !self.scopes.allows_node(current_root) {
            self.status = current_selection_unavailable_status().to_owned();
            return;
        }
        let Some(table) = self.content.table(current_root).cloned() else {
            self.status = "Current Table exposes no accessible rows".to_owned();
            return;
        };
        if table.cells.is_empty() {
            self.status = "Current Table exposes no accessible rows".to_owned();
            return;
        }
        self.content_view = Some(ContentViewState::for_table(
            table,
            self.scene
                .scene_id_for_runtime(current_root)
                .or(Some(restore_scene)),
            Some(current_root),
        ));
        self.status = if self
            .content_view
            .as_ref()
            .and_then(|view| view.table.as_ref())
            .is_some_and(|table| table.row_selection)
        {
            "Table view uses current accessible cells; Enter selects the current row".to_owned()
        } else {
            "Table view is read-only for the current accessible cells".to_owned()
        };
    }

    fn open_outline(&mut self) {
        if let Some(view) = self.content_view.as_mut() {
            view.mode = ContentViewMode::Outline;
            if let Some(model) = self.content.model(view.root) {
                view.outline_selected = model
                    .navigation
                    .headings
                    .iter()
                    .position(|id| *id == view.position)
                    .unwrap_or(0);
            }
            self.status = "Document outline — Enter reads from heading; Esc returns".to_owned();
        }
    }

    fn open_content_search(&mut self) {
        if let Some(view) = self.content_view.as_mut() {
            view.mode = ContentViewMode::Search;
            view.results = self.content.search(view.root, &view.query);
            view.result_selected = 0;
            self.status =
                "Content search covers indexed labels and currently loaded text".to_owned();
        }
    }

    async fn handle_content_view_command(&mut self, command: ContentViewCommand) {
        match command {
            ContentViewCommand::Continue => {}
            ContentViewCommand::Close => {
                let Some(view) = self.content_view.take() else {
                    return;
                };
                let table_returns_to_scene = view.table_returns_to_scene;
                if let Some(scene_id) = view.restore_scene
                    && self.scene.element(scene_id).is_some()
                {
                    self.focus.set(&self.scene, scene_id);
                } else {
                    self.focus
                        .reconcile_identity(&self.scene, view.restore_runtime, None);
                }
                self.status = if table_returns_to_scene {
                    "Table closed; current scene focus restored".to_owned()
                } else {
                    "Reader closed; document focus restored".to_owned()
                };
            }
            ContentViewCommand::ScrollReader(delta) => {
                self.scroll_reader_lines(delta).await;
            }
            ContentViewCommand::MoveBlocks(delta) => {
                let Some(view) = self.content_view.as_mut() else {
                    return;
                };
                let Some(model) = self.content.model(view.root) else {
                    self.content_view = None;
                    self.status = "Document disappeared; Reader closed".to_owned();
                    return;
                };
                let order = model.reading_order();
                let current = order
                    .iter()
                    .position(|id| *id == view.position)
                    .unwrap_or(0);
                let next = move_index(current, delta, order.len());
                if let Some(id) = order.get(next) {
                    view.position = *id;
                    view.reader_scroll = 0;
                }
                self.refresh_content_view().await;
            }
            ContentViewCommand::OpenOutline => self.open_outline(),
            ContentViewCommand::OpenSearch => self.open_content_search(),
            ContentViewCommand::OutlineMove(delta) => {
                if let Some(view) = self.content_view.as_mut()
                    && let Some(model) = self.content.model(view.root)
                {
                    view.outline_selected = move_index(
                        view.outline_selected,
                        delta,
                        model.navigation.headings.len(),
                    );
                }
            }
            ContentViewCommand::ChooseOutline => {
                if let Some(view) = self.content_view.as_mut()
                    && let Some(model) = self.content.model(view.root)
                    && let Some(id) = model.navigation.headings.get(view.outline_selected)
                {
                    view.position = *id;
                    view.reader_scroll = 0;
                    view.mode = ContentViewMode::Reader;
                }
                self.refresh_content_view().await;
            }
            ContentViewCommand::SearchChanged => {
                if let Some(view) = self.content_view.as_mut() {
                    if let Some(search) = view.full_search.as_mut() {
                        search.cancel();
                    }
                    view.full_search = None;
                    view.results = self.content.search(view.root, &view.query);
                    view.result_selected = 0;
                }
            }
            ContentViewCommand::SearchMove(delta) => {
                if let Some(view) = self.content_view.as_mut() {
                    view.result_selected =
                        move_index(view.result_selected, delta, view.results.len());
                }
            }
            ContentViewCommand::ChooseSearch => {
                if let Some(view) = self.content_view.as_mut()
                    && let Some(result) = view.results.get(view.result_selected)
                {
                    view.position = result.block_id;
                    view.mode = ContentViewMode::Reader;
                }
                self.refresh_content_view().await;
                if let Some(view) = self.content_view.as_mut() {
                    let query = view.query.trim().to_lowercase();
                    view.reader_scroll = super::content_view::reader_lines(
                        &view.reader_blocks,
                        self.viewport_width.saturating_sub(2).max(1),
                    )
                    .iter()
                    .position(|line| !query.is_empty() && line.to_lowercase().contains(&query))
                    .unwrap_or(0);
                }
            }
            ContentViewCommand::StartFullSearch => {
                if let Some(view) = self.content_view.as_mut() {
                    if view.query.trim().is_empty() {
                        self.status = "Enter a query before starting full search".to_owned();
                    } else if let Some(search) = self
                        .content
                        .begin_progressive_search(view.root, view.query.clone())
                    {
                        view.results.clear();
                        view.result_selected = 0;
                        let scope = if search.progress.total_blocks.is_some() {
                            "Full document search"
                        } else {
                            "Exposed semantic content search"
                        };
                        view.full_search = Some(search);
                        self.status = format!(
                            "{scope} started; Esc cancels immediately between bounded RPCs"
                        );
                    }
                }
            }
            ContentViewCommand::CancelFullSearch => {
                if let Some(search) = self
                    .content_view
                    .as_mut()
                    .and_then(|view| view.full_search.as_mut())
                {
                    search.cancel();
                    let cache = self.content.cache_metrics();
                    let scope = if search.progress.total_blocks.is_some() {
                        "Full search"
                    } else {
                        "Exposed semantic content search"
                    };
                    self.status = format!(
                        "{scope} cancelled after {} blocks and {} text RPCs; cache={} bytes/{} ranges",
                        search.progress.scanned_blocks,
                        search.progress.text_rpcs,
                        cache.bytes,
                        cache.ranges,
                    );
                }
            }
            ContentViewCommand::OpenStructure => {
                let Some((root, position)) = self
                    .content_view
                    .as_ref()
                    .map(|view| (view.root, view.position))
                else {
                    return;
                };
                let source = self
                    .content
                    .model(root)
                    .and_then(|model| model.block(position))
                    .map(|block| block.source);
                let Some(source) = source else { return };
                let task_source = self
                    .content
                    .model(root)
                    .and_then(|model| model.block(position))
                    .and_then(|block| block.interactive_sources.first().copied())
                    .or_else(|| {
                        self.content
                            .model(root)
                            .and_then(|model| model.block(position))
                            .filter(|block| {
                                matches!(block.kind, crate::content::ContentBlockKind::Link)
                            })
                            .map(|block| block.source)
                    });
                if let Some(task_source) = task_source
                    && let Some(scene_id) = self.scene.scene_id_for_runtime(task_source)
                {
                    self.focus.set(&self.scene, scene_id);
                    self.content_return = self.content_view.take();
                    self.status =
                        "Reader task focused; Esc returns to the saved content position".to_owned();
                    return;
                }
                if let Some(table) = self.content.table(source).cloned() {
                    if let Some(view) = self.content_view.as_mut() {
                        view.table = Some(table);
                        view.virtual_collection = None;
                        view.mode = ContentViewMode::Table;
                    }
                    self.status = "Table view uses semantic row/column positions".to_owned();
                } else if let Some(collection) = self
                    .content
                    .virtual_collections()
                    .iter()
                    .find(|collection| collection.owner == source)
                    .cloned()
                {
                    if let Some(view) = self.content_view.as_mut() {
                        view.virtual_collection = Some(collection);
                        view.table = None;
                        view.mode = ContentViewMode::VirtualCollection;
                    }
                    self.status =
                        "Collection view is limited to currently realized accessibility items"
                            .to_owned();
                } else {
                    self.status =
                        "Current content block has no structured navigation task".to_owned();
                }
            }
            ContentViewCommand::StructureMove { rows, columns } => {
                if let Some(view) = self.content_view.as_mut() {
                    if let Some(table) = view.table.as_mut() {
                        table.move_by(rows, columns);
                    } else if let Some(collection) = view.virtual_collection.as_mut() {
                        collection.move_realized(rows);
                    }
                }
            }
            ContentViewCommand::SelectCurrentTableRow => {
                let Some((table_owner, target_cell, label)) = self
                    .content_view
                    .as_ref()
                    .and_then(|view| view.table.as_ref())
                    .filter(|table| table.row_selection)
                    .and_then(|table| {
                        let target = table.position.cell?;
                        let label = table
                            .cells
                            .iter()
                            .find(|cell| cell.source == target)
                            .map(|cell| cell.label.clone())
                            .unwrap_or_else(|| "current row".to_owned());
                        Some((table.owner, target, label))
                    })
                else {
                    self.status =
                        "Current Table row is not selectable; continue reading".to_owned();
                    return;
                };
                let Some(table) = self.cache.node(table_owner) else {
                    self.status = current_selection_unavailable_status().to_owned();
                    return;
                };
                let Some(cell) = self.cache.node(target_cell) else {
                    self.status = current_selection_unavailable_status().to_owned();
                    return;
                };
                if table.role != SemanticRole::Table
                    || cell.role != SemanticRole::Cell
                    || !table
                        .capabilities
                        .contains(&SemanticCapability::SelectCurrentTableRow)
                    || !self.scopes.allows_node(table_owner)
                    || !self.scopes.allows_node(target_cell)
                {
                    self.status = current_selection_unavailable_status().to_owned();
                    return;
                }
                let table_locator = table.backend_locator.clone();
                let target_locator = cell.backend_locator.clone();
                let operation = BackendOperation::SelectCurrentTableRow {
                    table_locator: table_locator.clone(),
                    target_cell_locator: target_locator.clone(),
                };
                if self
                    .execute_verified_selection(target_cell, label, operation, UiIntent::Select)
                    .await
                {
                    self.content_view = None;
                }
            }
            ContentViewCommand::ActivateCurrentTableCell => {
                self.activate_current_table_cell().await;
            }
        }
    }

    async fn activate_current_table_cell(&mut self) {
        let Some((table_owner, target_cell, label)) = self
            .content_view
            .as_ref()
            .and_then(|view| view.table.as_ref())
            .and_then(|table| {
                let target = table.position.cell?;
                let label = table
                    .cells
                    .iter()
                    .find(|cell| cell.source == target)
                    .map(|cell| cell.label.clone())
                    .unwrap_or_else(|| "current cell".to_owned());
                Some((table.owner, target, label))
            })
        else {
            self.status = "Current Table cell is no longer available".to_owned();
            return;
        };
        let Some(table) = self.cache.node(table_owner) else {
            self.status = current_command_unavailable_status().to_owned();
            return;
        };
        let Some(cell) = self.cache.node(target_cell) else {
            self.status = current_command_unavailable_status().to_owned();
            return;
        };
        if table.role != SemanticRole::Table
            || cell.role != SemanticRole::Cell
            || !is_current_action_target(&cell.states)
            || !self.scopes.allows_node(table_owner)
            || !self.scopes.allows_node(target_cell)
        {
            self.status = current_command_unavailable_status().to_owned();
            return;
        }
        let table_locator = table.backend_locator.clone();
        let target_locator = cell.backend_locator.clone();
        if self
            .backend
            .current_table_cell_position(&table_locator, &target_locator)
            .await
            .is_err()
        {
            self.status = current_command_unavailable_status().to_owned();
            return;
        }
        let operation = match resolve_cached_node_operation(
            &self.cache,
            SemanticOperation::ActivateNode(target_cell),
        ) {
            Ok(BackendOperation::InvokeAction { locator, action }) => (locator, action),
            _ => {
                self.status = "Current Table cell exposes no Activate action".to_owned();
                return;
            }
        };
        let _ = self
            .invoke_action_with_transition(
                target_cell,
                UiIntent::Activate,
                operation.0,
                operation.1,
                label,
            )
            .await;
        self.content_view = None;
    }

    pub async fn progress_content_operations(&mut self) {
        if !self.application_available || !self.backend_available {
            return;
        }
        self.materialized_artifacts.retain(|a| !a.expired());
        self.refresh_inline_materialization().await;
        if self
            .capture_task
            .as_ref()
            .is_some_and(|task| task.is_finished())
            && let Some(task) = self.capture_task.take()
        {
            let result = task.await;
            if let Some(ticket) = self.capture_ticket.take()
                && self.runtime.complete(&ticket).is_ok()
            {
                match result {
                    Ok(Ok(completion)) => {
                        let valid = self
                            .cache
                            .node(completion.candidate.owner)
                            .is_some_and(|n| n.backend_locator == completion.candidate.locator)
                            && self.scopes.allows_node(completion.candidate.owner);
                        if valid {
                            self.status = format!(
                                "RenderedSnapshot (may be occluded): {}",
                                completion.artifact.path().display()
                            );
                            self.materialized_artifacts.push(completion.artifact);
                            if let Some(view) = &mut self.modality_view
                                && view
                                    .candidates
                                    .get(view.selected)
                                    .is_some_and(|c| c.locator == completion.candidate.locator)
                            {
                                view.resolved = Some(completion.modality);
                            }
                        } else {
                            self.status = crate::runtime::RuntimeError::StaleIdentity.to_string();
                        }
                    }
                    Ok(Err(error)) => self.status = error.to_string(),
                    Err(_) => self.status = crate::runtime::RuntimeError::Internal.to_string(),
                }
            }
        }
        if self
            .modality_task
            .as_ref()
            .is_some_and(|task| task.is_finished())
            && let Some(task) = self.modality_task.take()
        {
            let result = task.await;
            self.modality_progress = None;
            if let Some(view) = &mut self.modality_view {
                view.transfer_progress = None;
            }
            if let Some(ticket) = self.modality_ticket.take()
                && self.runtime.complete(&ticket).is_ok()
            {
                self.status = result.unwrap_or_else(|_| "Local handoff task failed".to_owned());
                // Every completed handoff invalidates the negotiated lease.
                // Reopening F4 negotiates anew; no stale fake Open remains.
                if let Some(view) = &mut self.modality_view {
                    view.capabilities = None;
                    if let Some(modality) = &mut view.resolved {
                        modality.negotiate(None);
                    }
                }
                self.runtime
                    .set_endpoint(crate::runtime::EndpointState::Disconnected);
            }
        }
        let Some(mut search) = self
            .content_view
            .as_mut()
            .and_then(|view| view.full_search.take())
        else {
            return;
        };
        if search.state == SearchState::Running {
            self.content
                .progressive_search_step(
                    &self.backend,
                    &self.cache,
                    &mut search,
                    SearchBudget::default(),
                )
                .await;
        }
        if let Some(view) = self.content_view.as_mut() {
            view.results = search.results.clone();
            if search.state == SearchState::Complete {
                self.status = completed_search_status(
                    search.progress,
                    search.results.len(),
                    self.content.cache().metrics().bytes,
                );
            }
            view.full_search = Some(search);
        }
    }

    /// Move within long individual blocks and across materialization windows.
    async fn scroll_reader_lines(&mut self, delta: isize) {
        let Some(view) = self.content_view.as_ref() else {
            return;
        };
        if view.mode != ContentViewMode::Reader {
            return;
        }
        let mut offset = view.reader_scroll as isize + delta;
        let width = self.viewport_width.saturating_sub(2).max(1);
        loop {
            let Some(view) = self.content_view.as_ref() else {
                return;
            };
            let Some(model) = self.content.model(view.root) else {
                return;
            };
            let order = model.reading_order();
            let index = order
                .iter()
                .position(|id| *id == view.position)
                .unwrap_or(0);
            let first_lines = super::content_view::reader_lines(
                &view.reader_blocks[..view.reader_blocks.len().min(1)],
                width,
            )
            .len()
            .max(1);
            let next = if offset < 0 && index > 0 {
                Some((index - 1, true))
            } else if offset >= first_lines as isize && index + 1 < order.len() {
                offset -= first_lines as isize;
                Some((index + 1, false))
            } else {
                None
            };
            if let Some((next, previous)) = next {
                if let Some(view) = self.content_view.as_mut() {
                    view.position = order[next];
                }
                self.refresh_content_view().await;
                if previous {
                    let lines = self
                        .content_view
                        .as_ref()
                        .map(|view| {
                            super::content_view::reader_lines(
                                &view.reader_blocks[..view.reader_blocks.len().min(1)],
                                width,
                            )
                            .len()
                        })
                        .unwrap_or(1);
                    offset += lines.max(1) as isize;
                }
            } else {
                let max = if index + 1 == order.len() {
                    first_lines
                        .saturating_sub(usize::from(self.viewport_height.saturating_sub(3).max(1)))
                } else {
                    first_lines.saturating_sub(1)
                };
                if let Some(view) = self.content_view.as_mut() {
                    view.reader_scroll = (offset.max(0) as usize).min(max);
                }
                break;
            }
        }
    }

    async fn refresh_content_view(&mut self) {
        let Some((root, position)) = self
            .content_view
            .as_ref()
            .map(|view| (view.root, view.position))
        else {
            return;
        };
        match self
            .content
            .materialize_viewport(
                &self.backend,
                &self.cache,
                root,
                position,
                MaterializationBudget::default(),
            )
            .await
        {
            Ok((blocks, report)) => {
                if let Some(view) = self.content_view.as_mut() {
                    view.reader_blocks = blocks;
                }
                self.status = if report.unavailable_blocks > 0 {
                    format!(
                        "Reader partial: {} block(s) could not be read",
                        report.unavailable_blocks
                    )
                } else {
                    format!(
                        "Reader loaded {} blocks (text_rpcs={} ranges={} cache={} bytes) in {:.3} ms",
                        report.requested_blocks,
                        report.backend_text_rpcs,
                        report.loaded_ranges,
                        report.cache.bytes,
                        report.duration_micros as f64 / 1000.0
                    )
                };
            }
            Err(error) => {
                self.status = format!("Reader content load failed: {error}");
            }
        }
    }

    async fn execute_focused(&mut self, requested_intent: UiIntent) {
        let Some(scene_id) = self.focus.current() else {
            self.status = "No focusable control".to_owned();
            return;
        };
        let Some(element) = self.scene.element(scene_id).cloned() else {
            self.status = "Focused control disappeared; press r to refresh".to_owned();
            return;
        };
        if matches!(element.kind, SceneElementKind::Field { .. }) {
            self.status = "Press Enter to edit the focused text input".to_owned();
            return;
        }
        if element.capability() == InteractionCapability::None {
            self.status = format!(
                "No compatible semantic action for \"{}\"",
                element_label(&element)
            );
            return;
        }
        if element.capability() == InteractionCapability::AdjustValue
            && !matches!(
                requested_intent,
                UiIntent::IncreaseValue | UiIntent::DecreaseValue
            )
        {
            self.status = format!("Adjust \"{}\" with Up/Down", element_label(&element));
            return;
        }
        let intent = if matches!(
            requested_intent,
            UiIntent::IncreaseValue | UiIntent::DecreaseValue
        ) {
            requested_intent
        } else {
            intent_for_element(&element)
        };
        if intent == UiIntent::BeginChoice {
            self.begin_choice();
            return;
        }
        if intent == UiIntent::BeginRead {
            self.begin_read().await;
            return;
        }
        let Some(runtime_id) = element.binding.as_ref().map(|binding| binding.runtime_id) else {
            self.status = "Scene element has no semantic binding".to_owned();
            return;
        };
        let Some(semantic_operation) = SemanticOperation::from_intent(runtime_id, intent) else {
            self.status = format!(
                "No backend operation is defined for \"{}\"",
                element_label(&element)
            );
            return;
        };
        let backend_operation = match resolve_backend_operation(&self.scene, semantic_operation) {
            Ok(operation) => operation,
            Err(error) => {
                self.status = format!("Cannot operate {}: {error}", element_label(&element));
                return;
            }
        };

        let operation_description = describe_operation(intent, &backend_operation);
        let popup_owner = (intent == UiIntent::Select)
            .then(|| self.active_popup_owner())
            .flatten();
        if matches!(
            backend_operation,
            BackendOperation::SelectCurrentItem { .. } | BackendOperation::SwitchCurrentPage { .. }
        ) {
            if self
                .execute_verified_selection(
                    runtime_id,
                    element_label(&element).to_owned(),
                    backend_operation,
                    intent,
                )
                .await
            {
                self.record_recent_command(runtime_id);
                if let Some(owner) = popup_owner {
                    self.close_popup_after_selection(owner).await;
                }
            }
            return;
        }
        if let BackendOperation::AdjustValue { locator, increase } = &backend_operation {
            let Some(node) = self.cache.node(runtime_id) else {
                self.status = "Value control became stale; refresh and retry".to_owned();
                return;
            };
            if node.backend_locator != *locator
                || !node
                    .capabilities
                    .contains(&crate::semantic::SemanticCapability::Value)
            {
                self.status =
                    "Value control became stale or unavailable; refresh and retry".to_owned();
                return;
            }
            match self.backend.adjust_value(locator, *increase).await {
                Ok(mutation) => {
                    let status = if (mutation.resulting - mutation.previous).abs() <= f64::EPSILON {
                        format!(
                            "Value unchanged for \"{}\" (authoritative {})",
                            element_label(&element),
                            mutation.resulting
                        )
                    } else if mutation.normalized {
                        format!(
                            "Value {} \"{}\" → {} (normalized)",
                            if *increase { "increased" } else { "decreased" },
                            element_label(&element),
                            mutation.resulting
                        )
                    } else if (mutation.resulting - mutation.requested).abs() <= f64::EPSILON {
                        format!(
                            "Value {} \"{}\" → {}",
                            if *increase { "increased" } else { "decreased" },
                            element_label(&element),
                            mutation.resulting
                        )
                    } else {
                        format!(
                            "Value outcome unverified for \"{}\"; authoritative {}",
                            element_label(&element),
                            mutation.resulting
                        )
                    };
                    match self.backend.refresh_node(locator, false).await {
                        Ok(node) => {
                            if let Err(error) = self.cache.refresh_node(node) {
                                self.status =
                                    format!("Value changed but cache refresh failed: {error}");
                                return;
                            }
                            self.rebuild_view_preserving_focus().await;
                            self.status = status;
                        }
                        Err(error) => {
                            let (reason, _) = value_operation_error_status(&error);
                            self.full_reload(Some(format!(
                                "Value confirmed as {}, but presentation refresh failed ({reason})",
                                mutation.resulting
                            )))
                            .await;
                        }
                    }
                }
                Err(error) => {
                    let (status, refresh) = value_operation_error_status(&error);
                    self.status = status;
                    if refresh {
                        self.full_reload(Some(self.status.clone())).await;
                    }
                }
            }
            return;
        }
        if let BackendOperation::InvokeAction { locator, action } = &backend_operation
            && matches!(
                intent,
                UiIntent::Activate
                    | UiIntent::Toggle
                    | UiIntent::Expand
                    | UiIntent::Collapse
                    | UiIntent::OpenMenu
            )
        {
            if self
                .invoke_action_with_transition(
                    runtime_id,
                    intent,
                    locator.clone(),
                    action.clone(),
                    element_label(&element).to_owned(),
                )
                .await
            {
                self.record_recent_command(runtime_id);
            }
            return;
        }
        let result = match &backend_operation {
            BackendOperation::InvokeAction { locator, action } => {
                self.backend.do_action(locator, action).await.map(|_| ())
            }
            BackendOperation::SelectCurrentItem { .. }
            | BackendOperation::SelectCurrentTableRow { .. }
            | BackendOperation::SwitchCurrentPage { .. } => {
                unreachable!("verified selection operations are handled above")
            }
            BackendOperation::SetTextContents { .. } => {
                unreachable!("text commits use commit_edit")
            }
            BackendOperation::SetComplexTextContents { .. } => {
                unreachable!("complex text commits use the external text session")
            }
            BackendOperation::AdjustValue { .. } => unreachable!("Value operations handled above"),
            BackendOperation::NativeKey { .. } => {
                unreachable!("raw native input uses the authority-checked experimental path")
            }
        };
        match result {
            Ok(_) => {
                self.record_recent_command(runtime_id);
                let status = format!(
                    "{} \"{}\" via {}",
                    operation_verb(intent),
                    element_label(&element),
                    operation_description
                );
                self.update_from_action_events(status).await;
                if let Some(owner) = popup_owner {
                    self.close_popup_after_selection(owner).await;
                }
            }
            Err(error) => {
                let (status, refresh) = operation_error_status(&error);
                self.status = status;
                if refresh {
                    let status = self.status.clone();
                    self.full_reload(Some(status)).await;
                }
            }
        }
    }

    async fn execute_cached_command(
        &mut self,
        runtime_id: RuntimeNodeId,
        expected_locator: &BackendLocator,
        intent: UiIntent,
    ) {
        if !self.commands.validates_current_target(
            runtime_id,
            expected_locator,
            self.scopes
                .scope_for_node(runtime_id)
                .unwrap_or(self.scopes.active()),
            intent,
        ) || !self.scopes.allows_node(runtime_id)
        {
            self.status = current_command_unavailable_status().to_owned();
            return;
        }
        let Some(node) = self.cache.node(runtime_id) else {
            self.status = current_command_unavailable_status().to_owned();
            return;
        };
        if node.backend_locator != *expected_locator {
            self.status =
                "Command target changed; choose it again from the current interface".into();
            return;
        }
        let label = node.name.clone().unwrap_or_else(|| node.role.to_string());
        let Some(operation) = SemanticOperation::from_intent(runtime_id, intent) else {
            self.status = format!("Command \"{label}\" has no executable semantic operation");
            return;
        };
        let backend_operation = match resolve_cached_node_operation(&self.cache, operation) {
            Ok(operation) => operation,
            Err(error) => {
                self.status = format!("Cannot execute command \"{label}\": {error}");
                return;
            }
        };
        let description = describe_operation(intent, &backend_operation);
        if matches!(
            backend_operation,
            BackendOperation::SwitchCurrentPage { .. }
        ) {
            if self
                .execute_verified_selection(runtime_id, label.clone(), backend_operation, intent)
                .await
            {
                self.record_recent_command(runtime_id);
            }
            return;
        }
        if let BackendOperation::InvokeAction { locator, action } = &backend_operation
            && matches!(
                intent,
                UiIntent::Activate
                    | UiIntent::Toggle
                    | UiIntent::Expand
                    | UiIntent::Collapse
                    | UiIntent::OpenMenu
            )
        {
            if self
                .invoke_action_with_transition(
                    runtime_id,
                    intent,
                    locator.clone(),
                    action.clone(),
                    label.clone(),
                )
                .await
            {
                self.record_recent_command(runtime_id);
            }
            return;
        }
        let result = match &backend_operation {
            BackendOperation::InvokeAction { locator, action } => {
                self.backend.do_action(locator, action).await.map(|_| ())
            }
            BackendOperation::SelectCurrentItem { .. }
            | BackendOperation::SelectCurrentTableRow { .. } => {
                unreachable!("command palette does not execute collection selection")
            }
            BackendOperation::SwitchCurrentPage { .. } => {
                unreachable!("verified page operations are handled above")
            }
            BackendOperation::SetTextContents { .. } => {
                unreachable!("command palette never edits text")
            }
            BackendOperation::SetComplexTextContents { .. } => {
                unreachable!("command palette never edits complex text")
            }
            BackendOperation::AdjustValue { .. } => {
                unreachable!("command palette never adjusts Value controls")
            }
            BackendOperation::NativeKey { .. } => {
                unreachable!("command palette never sends raw input")
            }
        };
        match result {
            Ok(()) => {
                self.record_recent_command(runtime_id);
                self.update_from_action_events(format!(
                    "{} \"{}\" via {}",
                    operation_verb(intent),
                    label,
                    description
                ))
                .await;
            }
            Err(error) => {
                let (status, refresh) = operation_error_status(&error);
                self.status = status;
                if refresh {
                    self.full_reload(Some(self.status.clone())).await;
                }
            }
        }
    }

    fn begin_choice(&mut self) {
        let Some(scene_id) = self.focus.current() else {
            self.status = "No focused choice control".to_owned();
            return;
        };
        let Some(element) = self.scene.element(scene_id) else {
            self.status = "Focused choice disappeared".to_owned();
            return;
        };
        let Some(binding) = element.binding.as_ref() else {
            self.status = "Choice control has no semantic binding".to_owned();
            return;
        };
        let Some(choice) = self.choices.get(binding.runtime_id).cloned() else {
            self.status = format!("Choices for \"{}\" are unavailable", element_label(element));
            return;
        };
        if !choice.is_interactive() {
            self.status = format!(
                "Choices for \"{}\" are unavailable through accessibility; control is read-only",
                element_label(element)
            );
            return;
        }
        tracing::debug!(
            owner_runtime_id = %binding.runtime_id,
            owner_scene_id = %scene_id,
            gui_disclosure_calls = 0,
            "opened terminal-native choice overlay"
        );
        self.status = "Choice overlay — ↑/↓ Navigate | Enter Select | Esc Cancel".to_owned();
        self.choice_overlay = Some(ChoiceOverlay::new(choice, scene_id, binding.runtime_id));
    }

    async fn execute_choice(
        &mut self,
        overlay: &ChoiceOverlay,
        option: crate::transcompile::ChoiceOption,
    ) {
        let Some(strategy) = option.selection.as_ref() else {
            self.status = format!("Choice \"{}\" has no semantic selection", option.label);
            self.choice_overlay = Some(overlay.clone());
            return;
        };
        let operation = match resolve_choice_backend_operation(&self.cache, strategy) {
            Ok(operation) => operation,
            Err(error) => {
                self.status = format!("Cannot select \"{}\": {error}", option.label);
                self.choice_overlay = Some(overlay.clone());
                return;
            }
        };
        let operation_name = describe_operation(UiIntent::Select, &operation);
        if matches!(operation, BackendOperation::SelectCurrentItem { .. }) {
            if self
                .execute_verified_selection(
                    option.runtime_id,
                    option.label.clone(),
                    operation,
                    UiIntent::Select,
                )
                .await
            {
                let restore_runtime = overlay.restore_runtime();
                if let Some(scene_id) = self.scene.scene_id_for_runtime(restore_runtime) {
                    self.focus.set(&self.scene, scene_id);
                }
            } else {
                self.choice_overlay = Some(overlay.clone());
            }
            return;
        }
        let result = match &operation {
            BackendOperation::InvokeAction { locator, action } => {
                self.backend.do_action(locator, action).await.map(|_| ())
            }
            BackendOperation::SelectCurrentItem { .. }
            | BackendOperation::SelectCurrentTableRow { .. }
            | BackendOperation::SwitchCurrentPage { .. } => {
                unreachable!("verified selection operations are handled above")
            }
            BackendOperation::SetTextContents { .. } => unreachable!("choice never edits text"),
            BackendOperation::SetComplexTextContents { .. } => {
                unreachable!("choice never edits complex text")
            }
            BackendOperation::AdjustValue { .. } => unreachable!("choice never adjusts Value"),
            BackendOperation::NativeKey { .. } => unreachable!("choice never sends raw input"),
        };
        match result {
            Ok(()) => {
                let restore_runtime = overlay.restore_runtime();
                self.update_from_action_events(format!(
                    "Selected \"{}\" via {} (GUI disclosure calls=0)",
                    option.label, operation_name
                ))
                .await;
                if let Some(scene_id) = self.scene.scene_id_for_runtime(restore_runtime) {
                    self.focus.set(&self.scene, scene_id);
                }
            }
            Err(error) => {
                let (status, refresh) = operation_error_status(&error);
                self.status = status;
                if refresh {
                    self.full_reload(Some(self.status.clone())).await;
                }
            }
        }
    }

    fn restore_choice_owner(&mut self, overlay: &ChoiceOverlay) {
        if self.focus.set(&self.scene, overlay.restore_scene()) {
            return;
        }
        if let Some(scene_id) = self.scene.scene_id_for_runtime(overlay.restore_runtime()) {
            self.focus.set(&self.scene, scene_id);
        }
    }

    fn active_popup_owner(&self) -> Option<RuntimeNodeId> {
        let scope = self.scopes.scope(self.scopes.active())?;
        if !matches!(
            scope.kind,
            crate::transcompile::InteractionScopeKind::Popup
                | crate::transcompile::InteractionScopeKind::MenuPopup
        ) {
            return None;
        }
        let graph = crate::semantic::RelationalSemanticGraph::new(&self.cache);
        graph.popup_owner(scope.root).or_else(|| {
            self.cache
                .node(scope.root)
                .and_then(|node| node.parent)
                .filter(|parent| {
                    self.cache
                        .node(*parent)
                        .is_some_and(|node| node.role == crate::semantic::SemanticRole::ComboBox)
                })
        })
    }

    async fn close_popup_after_selection(&mut self, owner: RuntimeNodeId) {
        let still_open = self
            .scopes
            .scope(self.scopes.active())
            .is_some_and(|scope| {
                matches!(
                    scope.kind,
                    crate::transcompile::InteractionScopeKind::Popup
                        | crate::transcompile::InteractionScopeKind::MenuPopup
                )
            });
        if !still_open {
            return;
        }
        let operation = SemanticOperation::ClosePopup(owner);
        let Ok(BackendOperation::InvokeAction { locator, action }) =
            resolve_cached_node_operation(&self.cache, operation)
        else {
            self.status
                .push_str("; popup remains open (no close operation available)");
            return;
        };
        match self.backend.do_action(&locator, &action).await {
            Ok(_) => {
                self.update_from_action_events(format!(
                    "Selection confirmed; closed popup via {}",
                    action.name
                ))
                .await;
            }
            Err(error) => {
                self.status = format!("Selection succeeded, but popup close failed: {error}");
            }
        }
    }

    async fn begin_edit(&mut self) {
        let Some(scene_id) = self.focus.current() else {
            self.status = "No focused text input".to_owned();
            return;
        };
        let Some(element) = self.scene.element(scene_id) else {
            self.status = "Focused control disappeared".to_owned();
            return;
        };
        if matches!(
            element.kind,
            SceneElementKind::Field {
                input_kind: crate::semantic::TextInputKind::Password,
                ..
            }
        ) {
            self.status = "Password editing is disabled by GUI2TUI".to_owned();
            return;
        }
        if element.capability() != InteractionCapability::EditText {
            // Qualified complete multi-line text (a composer) is edited in
            // place and written through the verified complete-text path.
            if matches!(element.kind, SceneElementKind::Field { .. })
                && let Some(binding) = element.binding.as_ref()
                && self.cache.node(binding.runtime_id).is_some_and(|node| {
                    node.capabilities
                        .contains(&SemanticCapability::EditComplexText)
                })
            {
                let label = element_label(element).to_owned();
                let (target, locator) = (binding.runtime_id, binding.backend_locator.clone());
                self.begin_complete_text_edit(target, locator, label).await;
                return;
            }
            self.status = format!("Text input \"{}\" is read-only", element_label(element));
            return;
        }
        let Some(binding) = element.binding.as_ref() else {
            self.status = "Text field has no semantic binding".to_owned();
            return;
        };
        self.begin_edit_target(binding.runtime_id, binding.backend_locator.clone())
            .await;
    }

    async fn begin_edit_target(&mut self, runtime_id: RuntimeNodeId, locator: BackendLocator) {
        let Some(binding) = self
            .refresh_current_binding(runtime_id, &locator, true)
            .await
        else {
            self.status = "Text target is no longer editable in the current scope".into();
            return;
        };
        let label = self
            .scene
            .elements
            .iter()
            .find(|element| {
                element.binding.as_ref().is_some_and(|binding| {
                    binding.runtime_id == runtime_id && binding.backend_locator == locator
                })
            })
            .map(|element| element_label(element).to_owned())
            .or_else(|| {
                self.cache
                    .node(runtime_id)
                    .and_then(|node| node.name.clone())
            })
            .unwrap_or_else(|| "Text".into());
        match self
            .native_input
            .read_authoritative_text(&self.backend, &self.cache, &binding)
            .await
        {
            Ok((targets, value)) => {
                self.edit_session = Some(EditSession::new_with_readback(
                    runtime_id,
                    locator,
                    targets.readback_target.locator,
                    value,
                    self.cache.generation(),
                ));
                self.status = format!(
                    "Editing \"{label}\" — Ctrl+S Apply only | Enter Apply+Submit | Esc Cancel | ←/→ Move"
                );
            }
            Err(error) => self.status = format!("Cannot edit \"{label}\": {error}"),
        }
    }

    async fn begin_complete_text_edit(
        &mut self,
        target: RuntimeNodeId,
        locator: BackendLocator,
        label: String,
    ) {
        if !self.scopes.allows_node(target)
            || crate::transcompile::document::secret_source(&self.cache, target)
        {
            self.status = format!("Cannot edit \"{label}\" in the current scope");
            return;
        }
        match self.backend.read_complete_multiline_text(&locator).await {
            Ok(text) => {
                let mut session = EditSession::new(target, locator, text, self.cache.generation());
                session.complete_text = true;
                self.edit_session = Some(session);
                self.status =
                    format!("Editing \"{label}\" — Enter/Ctrl+S Apply | Esc Cancel | ←/→ Move");
            }
            Err(error) => {
                self.status = format!("Cannot read complete text of \"{label}\": {error}")
            }
        }
    }

    /// Commit an inline complete-text session. Mirrors the external editor:
    /// fresh scope/capability check, conflict detection against a fresh read,
    /// resolved `ReplaceComplexText`, and authoritative readback.
    async fn commit_complete_text(&mut self) {
        let Some(session) = self.edit_session.as_ref() else {
            return;
        };
        let (target, locator) = (session.target, session.backend_locator.clone());
        let original = session.original_value.clone();
        let text = session.buffer.text().to_owned();
        let qualified = self.cache.node(target).is_some_and(|node| {
            node.backend_locator == locator
                && node
                    .capabilities
                    .contains(&SemanticCapability::EditComplexText)
        }) && self.scopes.allows_node(target);
        if !qualified {
            self.status = "Edited text target became stale; GUI was not mutated".to_owned();
            return;
        }
        match self.backend.read_complete_multiline_text(&locator).await {
            Ok(current) if current == original => {}
            Ok(_) => {
                self.status =
                    "Text changed in the application meanwhile; GUI was not overwritten (Esc, then retry)"
                        .to_owned();
                return;
            }
            Err(_) => {
                self.status =
                    "Text target is unavailable or unverified; GUI was not mutated".into();
                return;
            }
        }
        let operation = SemanticOperation::ReplaceComplexText {
            target,
            expected: original,
            text,
        };
        let operation = match resolve_cached_node_operation(&self.cache, operation) {
            Ok(operation) => operation,
            Err(error) => {
                self.status = format!("Text write unavailable: {error}");
                return;
            }
        };
        let BackendOperation::SetComplexTextContents {
            locator,
            expected,
            text,
        } = operation
        else {
            self.status = "Text write did not resolve to a complete-text operation".into();
            return;
        };
        match self
            .backend
            .replace_complete_multiline_text(&locator, &expected, &text)
            .await
        {
            Ok(mutation) if mutation.resulting == mutation.requested => {
                self.edit_session = None;
                self.changes.receipts = vec![format!(
                    "{} · {} · edit text",
                    Self::field_text_receipt(&mutation.resulting),
                    self.receipt_target(target)
                )];
                self.full_reload(Some(format!(
                    "Text update confirmed by readback — chars={}",
                    mutation.resulting.chars().count()
                )))
                .await;
            }
            Ok(_) => {
                self.status =
                    "Application accepted the write but readback differs; edit kept open".into()
            }
            Err(error) => self.status = format!("Text write rejected: {error}"),
        }
    }

    fn cancel_edit(&mut self) {
        if self.edit_session.take().is_some() {
            self.status = "Edit cancelled; GUI value unchanged".to_owned();
        }
    }

    pub async fn begin_external_text_interaction(&mut self) -> Result<ExternalTextSession, String> {
        if let Some((target, locator, label)) = self.external_text_target.take() {
            return self
                .begin_external_text_for_target(target, locator, label)
                .await;
        }
        let scene_id = self
            .focus
            .current()
            .ok_or_else(|| "No focused document text target".to_owned())?;
        let element = self
            .scene
            .element(scene_id)
            .ok_or_else(|| "Focused text target disappeared".to_owned())?;
        let binding = element
            .binding
            .as_ref()
            .ok_or_else(|| "Focused text target has no semantic binding".to_owned())?;
        let target = binding.runtime_id;
        let locator = binding.backend_locator.clone();
        let label = element_label(element).to_owned();
        self.begin_external_text_for_target(target, locator, label)
            .await
    }

    async fn begin_external_text_for_target(
        &mut self,
        target: RuntimeNodeId,
        locator: BackendLocator,
        label: String,
    ) -> Result<ExternalTextSession, String> {
        let node = self
            .cache
            .node(target)
            .ok_or_else(|| "Text target disappeared".to_owned())?;
        if node.backend_locator != locator
            || !node
                .capabilities
                .contains(&SemanticCapability::EditComplexText)
            || !self.scopes.allows_node(target)
        {
            return Err("Text target is no longer editable".into());
        }
        let scope = self
            .scopes
            .scope_for_node(target)
            .ok_or_else(|| "Text target has no active scope".to_owned())?;
        let generation = self
            .runtime
            .generation()
            .ok_or_else(|| "Application generation is unavailable".to_owned())?;
        let original = self
            .backend
            .read_complete_multiline_text(&locator)
            .await
            .map_err(|error| format!("Cannot acquire complete plain text: {error}"))?;
        let ticket = self
            .runtime
            .begin(
                crate::runtime::OperationKind::TextInteraction,
                crate::modality::CancellationToken::default(),
            )
            .map_err(|error| error.to_string())?;
        ExternalTextSession::new(
            target,
            locator,
            generation,
            scope,
            original,
            ticket.clone(),
            label,
        )
        .map_err(|error| {
            let _ = self.runtime.complete(&ticket);
            error.to_string()
        })
    }

    pub async fn finish_external_text_interaction(
        &mut self,
        mut session: ExternalTextSession,
        handler: HandlerOutcome,
    ) {
        self.synchronize_after_external_handler().await;
        match handler {
            HandlerOutcome::Unchanged => {
                if !self.complete_external_text_ticket(&mut session, false, "unchanged") {
                    return;
                }
                self.status = "External text unchanged; GUI was not mutated".to_owned();
            }
            HandlerOutcome::Failed { reason, modified } => {
                if !self.complete_external_text_ticket(&mut session, modified, "handler-failed") {
                    return;
                }
                self.status = if modified {
                    preserved_status(&mut session, &format!("{reason}; GUI was not mutated"))
                } else {
                    format!("{reason}; GUI was not mutated")
                };
            }
            HandlerOutcome::Modified(candidate) => {
                if self.runtime.generation() != Some(session.generation)
                    || self.cache.node(session.target).is_none_or(|node| {
                        node.backend_locator != session.locator
                            || !node
                                .capabilities
                                .contains(&SemanticCapability::EditComplexText)
                    })
                    || self.scopes.scope_for_node(session.target) != Some(session.scope)
                    || !self.scopes.allows_node(session.target)
                {
                    if !self.complete_external_text_ticket(&mut session, true, "stale-target") {
                        return;
                    }
                    self.status = preserved_status(
                        &mut session,
                        "External text target became stale; GUI was not mutated",
                    );
                    return;
                }

                let current = match self
                    .backend
                    .read_complete_multiline_text(&session.locator)
                    .await
                {
                    Ok(current) => current,
                    Err(_) => {
                        if !self.complete_external_text_ticket(&mut session, true, "read-failed") {
                            return;
                        }
                        self.status = preserved_status(
                            &mut session,
                            "External text target is unavailable or unverified; GUI was not mutated",
                        );
                        return;
                    }
                };
                if current != session.original {
                    if !self.complete_external_text_ticket(&mut session, true, "conflict") {
                        return;
                    }
                    self.status = preserved_status(
                        &mut session,
                        "External text conflict detected; GUI was not overwritten",
                    );
                    return;
                }

                let operation = SemanticOperation::ReplaceComplexText {
                    target: session.target,
                    expected: session.original.clone(),
                    text: candidate.clone(),
                };
                let operation = match resolve_cached_node_operation(&self.cache, operation) {
                    Ok(operation) => operation,
                    Err(error) => {
                        if !self.complete_external_text_ticket(
                            &mut session,
                            true,
                            "resolution-failed",
                        ) {
                            return;
                        }
                        self.status = preserved_status(
                            &mut session,
                            &format!("External text write became unavailable: {error}"),
                        );
                        return;
                    }
                };
                let BackendOperation::SetComplexTextContents {
                    locator,
                    expected,
                    text,
                } = operation
                else {
                    unreachable!("complex text operation must resolve to complete text write")
                };
                let result = self
                    .backend
                    .replace_complete_multiline_text(&locator, &expected, &text)
                    .await;
                if !self.complete_external_text_ticket(&mut session, true, "write-finished") {
                    return;
                }
                match result {
                    Ok(mutation) if mutation.resulting == mutation.requested => {
                        self.changes.receipts = vec![format!(
                            "{} · {} · edit text",
                            Self::field_text_receipt(&mutation.resulting),
                            self.receipt_target(session.target)
                        )];
                        self.full_reload(Some(format!(
                            "External text update confirmed — chars={}",
                            mutation.resulting.chars().count()
                        )))
                        .await;
                    }
                    Ok(_) => {
                        self.status = preserved_status(
                            &mut session,
                            "External text write was not authoritatively confirmed",
                        );
                        self.full_reload(Some(self.status.clone())).await;
                    }
                    Err(BackendError::ComplexTextConflict(_)) => {
                        self.status = preserved_status(
                            &mut session,
                            "External text conflict detected immediately before write; GUI was not overwritten",
                        );
                        self.full_reload(Some(self.status.clone())).await;
                    }
                    Err(BackendError::TextUpdateRejected(_))
                    | Err(BackendError::PermissionDenied { .. }) => {
                        self.status = preserved_status(
                            &mut session,
                            "Application rejected external text write",
                        );
                        self.full_reload(Some(self.status.clone())).await;
                    }
                    Err(_) => {
                        self.status = preserved_status(
                            &mut session,
                            "External text write could not be authoritatively verified",
                        );
                        self.full_reload(Some(self.status.clone())).await;
                    }
                }
            }
        }
    }

    /// External candidate/result handling has one final authority gate. If the
    /// ticket retired while the handler or backend was running, preserve a
    /// modified candidate when requested but leave the current generation's
    /// user-visible status untouched.
    fn complete_external_text_ticket(
        &mut self,
        session: &mut ExternalTextSession,
        preserve_candidate: bool,
        stage: &'static str,
    ) -> bool {
        match self.runtime.complete(&session.ticket) {
            Ok(()) => true,
            Err(completion) => {
                let candidate_preserved = preserve_candidate && session.preserve().is_some();
                tracing::debug!(
                    ?completion,
                    operation_id = session.ticket.operation_id(),
                    candidate_preserved,
                    stage,
                    "retired external text result discarded before publication"
                );
                false
            }
        }
    }

    async fn synchronize_after_external_handler(&mut self) {
        self.check_application_available().await;
        if !self.application_available {
            return;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
        let mut events = Vec::new();
        while let Ok(event) = self.event_subscription.try_recv() {
            events.push(event);
        }
        if let Some(EventDelivery::ResyncRequired { dropped }) =
            self.event_subscription.take_resync()
        {
            self.resynchronize_after_overflow(dropped).await;
            return;
        }
        if !events.is_empty() {
            self.apply_event_batch(events, None).await;
        }
    }

    async fn begin_text_range(
        &mut self,
        target: RuntimeNodeId,
        locator: BackendLocator,
        read_only: bool,
    ) {
        let result = async {
            let original = self.backend.read_authoritative_text(&locator).await.map_err(|e| e.to_string())?;
            let ranges = self.backend.text_selections(&locator).await.map_err(|e| e.to_string())?;
            if read_only {
                let selected = ranges.iter().map(|(start, end)| {
                    let text: String = original.chars().skip((*start).max(0) as usize)
                        .take((end - start).max(0) as usize).collect();
                    format!("[{start},{end}): {text}")
                }).collect::<Vec<_>>().join("; ");
                self.status = format!("Text selection (Unicode characters): {}", if selected.is_empty() { "none" } else { &selected });
            } else {
                let (start, end) = ranges.first().copied().unwrap_or((0, 0));
                let count = original.chars().count();
                let mut session = EditSession::new(target, locator, original, self.cache.generation());
                session.range_parameter = true;
                session.buffer = crate::tui::edit::EditBuffer::new(format!("{start}:{end}:"));
                self.edit_session = Some(session);
                self.status = format!("Edit range — start:end:text; Unicode characters, end exclusive, length {count}. Empty range inserts; empty text deletes");
            }
            Ok::<(), String>(())
        }.await;
        if let Err(error) = result {
            self.status = error;
        }
    }

    async fn commit_text_range(&mut self) {
        let Some(session) = self.edit_session.as_ref() else {
            return;
        };
        if !session.can_commit() {
            self.status = "Text changed; cancel and reopen range editor".into();
            return;
        }
        let mut parts = session.buffer.text().splitn(3, ':');
        let start = parts.next().and_then(|s| s.parse::<usize>().ok());
        let end = parts.next().and_then(|s| s.parse::<usize>().ok());
        let replacement = parts.next();
        let (Some(start), Some(end), Some(replacement)) = (start, end, replacement) else {
            self.status = "Use start:end:text with Unicode character offsets".into();
            return;
        };
        let (target, locator, expected, replacement) = (
            session.target,
            session.backend_locator.clone(),
            session.original_value.clone(),
            replacement.to_owned(),
        );
        let authority = match OperationAuthority::capture(
            &self.runtime,
            &self.application_locator,
            target,
            &locator,
            &self.cache,
            &self.scopes,
        ) {
            Ok(authority) => authority,
            Err(_) => {
                self.status = current_command_unavailable_status().into();
                return;
            }
        };
        let ticket = match self.runtime.begin(
            crate::runtime::OperationKind::TextInteraction,
            crate::modality::CancellationToken::default(),
        ) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.status = error.to_string();
                return;
            }
        };
        if authority
            .validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
            .is_err()
            || !self.runtime.validates_ticket(&ticket)
        {
            self.runtime.complete(&ticket).ok();
            self.status = current_command_unavailable_status().into();
            return;
        }
        let result = self
            .backend
            .replace_text_range(&locator, &expected, start, end, &replacement)
            .await;
        if self.runtime.complete(&ticket).is_err() {
            return;
        }
        self.edit_session = None;
        let status = match result {
            Ok(actual) => format!(
                "Text range verified by authoritative readback ({} characters)",
                actual.chars().count()
            ),
            Err(error) => {
                format!("Range edit not confirmed; partial delivery is possible: {error}")
            }
        };
        self.full_reload(Some(status)).await;
    }

    async fn begin_value_parameter(&mut self, target: RuntimeNodeId, locator: BackendLocator) {
        match self.backend.value_parameters(&locator).await {
            Ok((current, minimum, maximum)) => {
                let mut session = EditSession::new(
                    target,
                    locator,
                    current.to_string(),
                    self.cache.generation(),
                );
                session.value_parameter = true;
                self.edit_session = Some(session);
                self.status =
                    format!("Set value — range {minimum}…{maximum}; Enter Apply; Esc Cancel");
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    async fn commit_value_parameter(&mut self) {
        let Some(session) = self.edit_session.as_ref() else {
            return;
        };
        if !session.can_commit() {
            self.status = "Value changed externally; cancel and reopen the parameter".into();
            return;
        }
        let Ok(requested) = session.buffer.text().trim().parse::<f64>() else {
            self.status = "Enter a finite number".into();
            return;
        };
        if !requested.is_finite() {
            self.status = "Enter a finite number".into();
            return;
        }
        let expected = session
            .original_value
            .parse::<f64>()
            .expect("authoritative Value parameter");
        let locator = session.backend_locator.clone();
        let authority = match OperationAuthority::capture(
            &self.runtime,
            &self.application_locator,
            session.target,
            &locator,
            &self.cache,
            &self.scopes,
        ) {
            Ok(authority) => authority,
            Err(_) => {
                self.status = current_command_unavailable_status().into();
                return;
            }
        };
        let ticket = match self.runtime.begin(
            crate::runtime::OperationKind::TextInteraction,
            crate::modality::CancellationToken::default(),
        ) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.status = error.to_string();
                return;
            }
        };
        if authority
            .validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
            .is_err()
            || !self.runtime.validates_ticket(&ticket)
        {
            self.runtime.complete(&ticket).ok();
            self.status = current_command_unavailable_status().into();
            return;
        }
        let target = self.receipt_target(session.target);
        let result = self.backend.set_value(&locator, expected, requested).await;
        if self.runtime.complete(&ticket).is_err() {
            return;
        }
        match result {
            Ok(value) => {
                self.edit_session = None;
                self.changes.receipts = vec![format!(
                    "Readback {} → {} (requested {}) · {target}",
                    value.previous, value.resulting, value.requested
                )];
                self.full_reload(Some(format!(
                    "Value {} → {} (requested {}; {})",
                    value.previous,
                    value.resulting,
                    value.requested,
                    if value.previous == value.resulting {
                        "unchanged or outside range"
                    } else if value.normalized {
                        "normalized by application"
                    } else {
                        "readback confirmed"
                    }
                )))
                .await;
            }
            Err(error) => self.status = error.to_string(),
        }
    }

    async fn commit_edit(&mut self, submit_after_edit: bool) {
        if self
            .edit_session
            .as_ref()
            .is_some_and(|session| session.range_parameter)
        {
            self.commit_text_range().await;
            return;
        }
        if self
            .edit_session
            .as_ref()
            .is_some_and(|session| session.value_parameter)
        {
            self.commit_value_parameter().await;
            return;
        }
        if self
            .edit_session
            .as_ref()
            .is_some_and(|session| session.complete_text)
        {
            self.commit_complete_text().await;
            return;
        }
        let Some(session) = self.edit_session.as_ref() else {
            return;
        };
        let target = session.target;
        if !session.can_commit() {
            self.status =
                "Input changed externally; cancel or reload before editing again".to_owned();
            return;
        }
        let source_locator = session.backend_locator.clone();
        let original_value = session.original_value.clone();
        let original_readback = session.readback_locator.clone();
        let text = session.buffer.text().to_owned();
        if let Some(session) = self.edit_session.as_mut() {
            session.commit_pending = true;
        }

        let Some(binding) = self
            .refresh_current_binding(target, &source_locator, true)
            .await
        else {
            if let Some(session) = self.edit_session.as_mut() {
                session.commit_pending = false;
            }
            self.status = "Edited control became stale; Edit was not delivered".to_owned();
            return;
        };
        let edit_operation = SemanticOperation::ReplaceText {
            target,
            text: text.clone(),
        };
        match self
            .native_input
            .read_authoritative_text(&self.backend, &self.cache, &binding)
            .await
        {
            Ok((targets, current))
                if targets.readback_target.locator == original_readback
                    && current == original_value => {}
            _ => {
                if let Some(session) = self.edit_session.as_mut() {
                    session.commit_pending = false;
                    session.mark_external_change();
                }
                self.status =
                    "Input changed or could not be read; cancel and reload before editing".into();
                return;
            }
        }
        let edit_backend_operation =
            match resolve_cached_node_operation(&self.cache, edit_operation) {
                Ok(operation) => operation,
                Err(error) => {
                    if let Some(session) = self.edit_session.as_mut() {
                        session.commit_pending = false;
                    }
                    self.status = format!("Text edit is no longer supported: {error}");
                    return;
                }
            };
        if !matches!(
            edit_backend_operation,
            BackendOperation::SetTextContents { ref locator, .. } if locator == &source_locator
        ) {
            if let Some(session) = self.edit_session.as_mut() {
                session.commit_pending = false;
            }
            self.status = "Text edit target changed before delivery".to_owned();
            return;
        }
        let authority = match OperationAuthority::capture(
            &self.runtime,
            &self.application_locator,
            target,
            &source_locator,
            &self.cache,
            &self.scopes,
        ) {
            Ok(authority) => authority,
            Err(outcome) => {
                if let Some(session) = self.edit_session.as_mut() {
                    session.commit_pending = false;
                }
                self.status = transition_status(outcome, "text input", UiIntent::CommitEdit);
                return;
            }
        };
        let ticket = match self.runtime.begin(
            crate::runtime::OperationKind::TextInteraction,
            crate::modality::CancellationToken::default(),
        ) {
            Ok(ticket) => ticket,
            Err(error) => {
                if let Some(session) = self.edit_session.as_mut() {
                    session.commit_pending = false;
                }
                self.status = error.to_string();
                return;
            }
        };
        tracing::debug!(target = %target, chars = text.chars().count(), "executing semantic text edit");
        let edit_delivery = {
            let authority_check = || {
                if !self.runtime.validates_ticket(&ticket) {
                    return Err(ActuationError::AuthorityRejected(
                        "operation ticket is no longer authorized".to_owned(),
                    ));
                }
                authority
                    .validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
                    .map_err(|outcome| ActuationError::AuthorityRejected(format!("{outcome:?}")))
            };
            self.native_input
                .edit(
                    &self.backend,
                    &self.cache,
                    &binding,
                    SemanticActuation::Edit {
                        desired: text,
                        expected: Some(original_value),
                    },
                    &authority_check,
                )
                .await
        };
        if let Err(completion) = self.runtime.complete(&ticket) {
            tracing::debug!(
                ?completion,
                "retired text edit result discarded before publication"
            );
            self.edit_session = None;
            return;
        }
        let edit_result = match edit_delivery {
            Ok(result) => result,
            Err(error) => {
                if let Some(session) = self.edit_session.as_mut() {
                    session.commit_pending = false;
                }
                self.status = format!(
                    "Text edit was not verified by authoritative readback; Submit aborted: {error}"
                );
                return;
            }
        };
        self.changes.receipts = vec![format!(
            "{} · {} · edit text",
            Self::field_text_receipt(&edit_result.observed_text),
            self.receipt_target(target)
        )];
        let readback_locator = edit_result.trace.targets.readback_target.locator.clone();

        // Text replacement and form/navigation submission are separate
        // semantic operations. Establish the post-edit baseline from the
        // authoritative node before observing the explicit Submit action, so
        // the observer reports Submit's effects rather than the text write.
        let before_surface = match self.backend.refresh_node(&readback_locator, false).await {
            Ok(node) => {
                if self.cache.refresh_node(node).is_ok() {
                    self.rebuild_view_preserving_focus().await;
                }
                SurfaceSnapshot::from_cache(&self.cache)
            }
            Err(_) => SurfaceSnapshot::from_cache(&self.cache),
        };
        self.capability_graph.record_observation(
            target,
            CapabilityOperation::SetText,
            CapabilityEffect::TextChanged,
        );

        if !submit_after_edit {
            self.edit_session = None;
            self.status = format!(
                "Text edit verified by authoritative readback ({} characters); Submit not requested",
                edit_result.observed_text.chars().count()
            );
            return;
        }
        self.edit_session = None;
        self.status = match self
            .execute_semantic_submit(target, &source_locator, before_surface)
            .await
        {
            Ok(trace) => format_actuation_status("Semantic Submit", &trace),
            Err(reason) => format!(
                "Edit verified ({} characters); Semantic Submit unsupported or unconfirmed: {reason}. Alt-Enter is the explicit Raw Enter experiment",
                edit_result.observed_text.chars().count()
            ),
        };
    }

    async fn refresh_current_binding(
        &mut self,
        target: RuntimeNodeId,
        locator: &BackendLocator,
        require_editable: bool,
    ) -> Option<SceneBinding> {
        OperationAuthority::capture(
            &self.runtime,
            &self.application_locator,
            target,
            locator,
            &self.cache,
            &self.scopes,
        )
        .ok()?
        .validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
        .ok()?;
        let fresh = self.backend.refresh_node(locator, false).await.ok()?;
        if fresh.backend_locator != *locator
            || (require_editable
                && (fresh.text_input_kind != Some(crate::semantic::TextInputKind::Plain)
                    || !fresh.capabilities.contains(&SemanticCapability::EditText)))
        {
            return None;
        }
        self.cache.refresh_node(fresh).ok()?;
        self.rebuild_view_preserving_focus().await;
        if !self.scopes.allows_node(target) {
            return None;
        }
        let node = self.cache.node(target)?;
        if node.backend_locator != *locator {
            return None;
        }
        if require_editable {
            resolve_cached_node_operation(
                &self.cache,
                SemanticOperation::ReplaceText {
                    target,
                    text: String::new(),
                },
            )
            .ok()?;
            return Some(SceneBinding {
                runtime_id: target,
                backend_locator: locator.clone(),
                semantic_role: node.role.clone(),
                actions: node.actions.clone(),
                capability: InteractionCapability::EditText,
                default_intent: UiIntent::BeginEdit,
            });
        }
        self.scene
            .scene_id_for_runtime(target)
            .and_then(|scene_id| self.scene.element(scene_id))
            .and_then(|element| element.binding.clone())
            .filter(|binding| binding.backend_locator == *locator)
    }

    async fn execute_semantic_submit(
        &mut self,
        target: RuntimeNodeId,
        locator: &BackendLocator,
        before_surface: SurfaceSnapshot,
    ) -> Result<ActuationTrace, String> {
        let _binding = self
            .refresh_current_binding(target, locator, false)
            .await
            .ok_or_else(|| "target became stale before Submit".to_owned())?;
        let operation =
            resolve_cached_node_operation(&self.cache, SemanticOperation::SubmitNode(target))
                .map_err(|error| error.to_string())?;
        let BackendOperation::InvokeAction { action, .. } = operation else {
            return Err("fresh operation did not resolve to a semantic action".to_owned());
        };
        let authority = OperationAuthority::capture(
            &self.runtime,
            &self.application_locator,
            target,
            locator,
            &self.cache,
            &self.scopes,
        )
        .map_err(|outcome| format!("authority rejected Submit: {outcome:?}"))?;
        let ticket = self
            .runtime
            .begin(
                crate::runtime::OperationKind::NativeInput,
                crate::modality::CancellationToken::default(),
            )
            .map_err(|error| error.to_string())?;
        let delivery = async {
            if !self.runtime.validates_ticket(&ticket) {
                return Err("operation ticket is no longer authorized".to_owned());
            }
            if let Err(outcome) =
                authority.validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
            {
                return Err(format!("authority became stale: {outcome:?}"));
            }

            // Resolve by the fresh action name at invocation time. The
            // provider's numeric index captured in an older SceneBinding is
            // never used.
            if !self.runtime.validates_ticket(&ticket) {
                return Err("operation ticket is no longer authorized".to_owned());
            }
            let direct = self.backend.do_action_by_name(locator, &action.name).await;
            match direct {
                Ok(delivered) => Ok(ActuationTrace {
                    target,
                    action: SemanticActionKind::Submit,
                    strategy: ActuationStrategy::AccessibilityAction(delivered),
                    delivery: DeliveryStatus::Success,
                    observation: None,
                    window: None,
                    native_window: None,
                    window_activation_requested: false,
                    window_activation_verified: false,
                    focus_target: None,
                    focus_requested: false,
                    focus_verified: false,
                    key_sent: false,
                    result: "delivery-succeeded".to_owned(),
                }),
                Err(direct_error) => Err(format!(
                    "semantic Submit delivery failed; raw Enter is a separate explicit operation: {direct_error}"
                )),
            }
        }
        .await;
        let mut trace = match delivery {
            Ok(trace) => trace,
            Err(error) => {
                let _ = self.runtime.complete(&ticket);
                return Err(error);
            }
        };
        let learning_context = self.capability_graph.context_signature(target);
        let learning_scope = self
            .capability_graph
            .objects()
            .object(target)
            .map(|object| object.interaction_scope);
        let learning_operation = CapabilityOperation::AccessibilityInvoke(action.name.clone());
        let observer = ActuationObserver::new(ObservationPolicy::default());
        let context = before_surface.context(target, locator.clone(), "SemanticSubmit");
        let observation = observer.observe(&before_surface, &context, self).await;
        self.runtime
            .complete(&ticket)
            .map_err(|error| format!("operation ticket retired: {error}"))?;
        if let (Some(signature), Some(scope)) = (learning_context, learning_scope) {
            self.capability_graph.record_observation_with_context(
                locator.clone(),
                scope,
                target,
                signature,
                learning_operation,
                capability_effect(&observation),
            );
        }
        trace.observation = Some(observation);

        Ok(trace)
    }

    async fn submit_focused_semantically(&mut self) {
        let Some(binding) = self
            .focus
            .current()
            .and_then(|scene_id| self.scene.element(scene_id))
            .and_then(|element| element.binding.clone())
        else {
            self.status = "No exact semantic target for Submit".to_owned();
            return;
        };
        let before = SurfaceSnapshot::from_cache(&self.cache);
        self.status = match self
            .execute_semantic_submit(binding.runtime_id, &binding.backend_locator, before)
            .await
        {
            Ok(trace) => format_actuation_status("Semantic Submit", &trace),
            Err(reason) => format!("Semantic Submit unsupported: {reason}"),
        };
    }

    async fn send_raw_enter_to_focused(&mut self) {
        if self.backend.as_atspi().is_none() {
            self.status = "Raw Enter is unavailable through this Accessibility backend".into();
            return;
        }
        let Some(binding) = self
            .focus
            .current()
            .and_then(|scene_id| self.scene.element(scene_id))
            .and_then(|element| element.binding.clone())
        else {
            self.status = "Raw Enter refused: no exact semantic target".to_owned();
            return;
        };
        let target = binding.runtime_id;
        let locator = binding.backend_locator.clone();
        let Some(fresh_binding) = self.refresh_current_binding(target, &locator, false).await
        else {
            self.status = "Raw Enter refused: target became stale".to_owned();
            return;
        };
        let operation = match resolve_cached_node_operation(
            &self.cache,
            SemanticOperation::SendKeyEnter(target),
        ) {
            Ok(operation) => operation,
            Err(error) => {
                self.status = format!("Raw Enter unsupported: {error}");
                return;
            }
        };
        if !matches!(
            operation,
            BackendOperation::NativeKey {
                primitive: crate::capability::KeyboardPrimitive::ENTER,
                ..
            }
        ) {
            self.status = "Raw Enter refused: operation resolution was ambiguous".to_owned();
            return;
        }
        let authority = match OperationAuthority::capture(
            &self.runtime,
            &self.application_locator,
            target,
            &locator,
            &self.cache,
            &self.scopes,
        ) {
            Ok(authority) => authority,
            Err(outcome) => {
                self.status = format!("Raw Enter refused by current authority: {outcome:?}");
                return;
            }
        };
        let ticket = match self.runtime.begin(
            crate::runtime::OperationKind::NativeInput,
            crate::modality::CancellationToken::default(),
        ) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.status = error.to_string();
                return;
            }
        };
        let learning_context = self.capability_graph.context_signature(target);
        let learning_scope = self
            .capability_graph
            .objects()
            .object(target)
            .map(|object| object.interaction_scope);
        let before = SurfaceSnapshot::from_cache(&self.cache);
        let delivery = {
            let authority_check = || {
                if !self.runtime.validates_ticket(&ticket) {
                    return Err(ActuationError::AuthorityRejected(
                        "operation ticket is no longer authorized".to_owned(),
                    ));
                }
                authority
                    .validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
                    .map_err(|outcome| ActuationError::AuthorityRejected(format!("{outcome:?}")))
            };
            self.native_input
                .deliver_raw_enter(&self.backend, &self.cache, &fresh_binding, &authority_check)
                .await
        };
        let mut trace = match delivery {
            Ok(trace) => trace,
            Err(error) => {
                let _ = self.runtime.complete(&ticket);
                self.status = format!("Raw Enter delivery rejected: {error}");
                return;
            }
        };
        let context = before.context(target, locator.clone(), "RawEnter");
        let observation = ActuationObserver::new(ObservationPolicy::default())
            .observe(&before, &context, self)
            .await;
        if let Err(error) = self.runtime.complete(&ticket) {
            tracing::debug!(?error, "retired Raw Enter result discarded before learning");
            return;
        }
        if let (Some(signature), Some(scope)) = (learning_context, learning_scope) {
            let _ = self
                .capability_graph
                .record_observation_with_context(
                    locator,
                    scope,
                    target,
                    signature,
                    CapabilityOperation::Keyboard(KeyboardPrimitive::ENTER),
                    capability_effect(&observation),
                )
                .is_some();
        }
        trace.observation = Some(observation);
        self.status = format_actuation_status("Raw Enter", &trace);
    }

    async fn full_reload(&mut self, success_status: Option<String>) {
        // A full refresh is a correctness boundary. Read the current public
        // Accessible tree instead of trusting cache residency, which may lag
        // surface destruction when a structural event was lost.
        if !self.application_available {
            return;
        }
        let previous_scope = self.scopes.active();
        let previous_scene = self.focus.current();
        let previous_binding = previous_scene
            .and_then(|id| self.scene.element(id))
            .and_then(|element| element.binding.as_ref());
        let previous_runtime = previous_binding.map(|binding| binding.runtime_id);
        let previous_locator = previous_binding.map(|binding| binding.backend_locator.clone());
        if let (Some(scene_id), Some(runtime_id), Some(locator)) =
            (previous_scene, previous_runtime, previous_locator.clone())
        {
            self.scope_focus_history.insert(
                previous_scope,
                FocusAnchor {
                    scene_id,
                    runtime_id,
                    locator,
                },
            );
        }
        let started = Instant::now();
        let cancellation = self.refresh_cancel.clone();
        let snapshot = tokio::select! {
            snapshot = load_snapshot(&self.backend, &self.application_locator,
                self.inspect_options, BootstrapStrategy::Walk) => snapshot,
            _ = async {
                while !cancellation.is_cancelled() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => {
                self.refresh_cancel = crate::modality::CancellationToken::default();
                self.status = "Refresh cancelled; previous snapshot retained".into();
                return;
            }
        };
        self.refresh_cancel = crate::modality::CancellationToken::default();
        match snapshot {
            Ok(bootstrap) => {
                if !self
                    .runtime
                    .validates_application(&bootstrap.root.backend_locator)
                {
                    self.application_gone().await;
                    return;
                }
                let snapshot_ms = started.elapsed().as_millis();
                // Stage the authoritative frame until its document and scopes
                // validate. A cache generation change alone must not turn a
                // failed refresh into successful execution revalidation.
                let mut next_cache = self.cache.clone();
                if let Err(error) = next_cache.full_refresh(bootstrap.root) {
                    self.status = format!("Full refresh fallback failed: {error}");
                    return;
                }
                if let Err(error) =
                    enrich_relational_cache(&self.backend, &mut next_cache, self.presentation_mode)
                        .await
                {
                    self.status = format!("Relation enrichment failed: {error}");
                    return;
                }
                qualify_complete_text_capabilities(&self.backend, &mut next_cache).await;
                let table_positions =
                    match collect_table_positions(&self.backend, &next_cache, &self.refresh_cancel)
                        .await
                    {
                        Ok(positions) => positions,
                        Err(error) => {
                            self.status = format!("Table position collection failed: {error}");
                            return;
                        }
                    };
                let (document, scopes) = match organize_live_document(
                    &self.backend,
                    &next_cache,
                    document_identity(&self.runtime, next_cache.generation()),
                    &table_positions,
                    &self.refresh_cancel,
                )
                .await
                {
                    Ok(frame) => frame,
                    Err(error) => {
                        self.status = format!("Logical document rebuild failed: {error}");
                        return;
                    }
                };
                self.cache = next_cache;
                self.changes.update(&document);
                self.document = document;
                crate::transcompile::document::annotations::apply(
                    &mut self.document,
                    self.decision_annotation_mode,
                );
                self.scopes = scopes;
                self.content.adopt_document(
                    &self.cache,
                    &self.document.content,
                    &self.document.tables,
                    &self.document.virtual_collections,
                );
                let Ok((mut scene, scopes, mut commands, choices)) = build_document_view(
                    &self.cache,
                    self.presentation_mode,
                    self.content.catalog(),
                    &self.document,
                    &self.scopes,
                ) else {
                    self.status = "Contextual scene rebuild failed".to_owned();
                    return;
                };
                self.refresh_capability_projection(&mut scene, &mut commands, &scopes);
                self.scene = scene;
                self.scene_cache_generation = self.cache.generation();
                self.scopes = scopes;
                self.commands = commands;
                self.choices = choices;
                self.refresh_public_action_palette();
                self.recollect_spatial_layout().await;
                let restore_anchor = (self.scopes.active() != previous_scope)
                    .then(|| self.scope_focus_history.get(&self.scopes.active()).cloned())
                    .flatten();
                let restore_runtime = restore_anchor
                    .as_ref()
                    .map(|anchor| anchor.runtime_id)
                    .or(previous_runtime);
                let restore_locator = restore_anchor
                    .as_ref()
                    .map(|anchor| &anchor.locator)
                    .or(previous_locator.as_ref());
                self.focus
                    .reconcile_identity(&self.scene, restore_runtime, restore_locator);
                self.prune_runtime_history();
                let restored_scene = self.focus.current();
                let restored_runtime = restored_scene
                    .and_then(|id| self.scene.element(id))
                    .and_then(|element| element.binding.as_ref())
                    .map(|binding| binding.runtime_id);
                tracing::debug!(
                    refresh = "full",
                    previous_scope = %previous_scope,
                    active_scope = %self.scopes.active(),
                    previous_scene_id = ?previous_scene.map(SceneElementId::get),
                    previous_runtime_id = ?previous_runtime.map(RuntimeNodeId::get),
                    history_scene_id = ?restore_anchor.map(|anchor| anchor.scene_id.get()),
                    restored_scene_id = ?restored_scene.map(SceneElementId::get),
                    restored_runtime_id = ?restored_runtime.map(RuntimeNodeId::get),
                    "restored exact semantic focus after contextual scene rebuild"
                );
                self.application_available = true;
                self.status = format!(
                    "{} — {} nodes via {} in {snapshot_ms} ms full_snapshots={}",
                    success_status.unwrap_or_else(|| "Refreshed".to_owned()),
                    bootstrap.metrics.node_count,
                    bootstrap.metrics.strategy,
                    self.cache.full_snapshot_count()
                );
                self.ensure_focus_visible();
                tracing::debug!(
                    target: "gui2tui::product",
                    refresh_ms = started.elapsed().as_secs_f64() * 1000.0,
                    full_snapshots = self.cache.full_snapshot_count(),
                    "full semantic refresh completed"
                );
            }
            Err(error) if application_is_gone(&error) => {
                self.application_gone().await;
            }
            Err(error) => {
                self.status = format!("Refresh failed: {error}");
            }
        }
    }

    async fn execute_verified_selection(
        &mut self,
        runtime_id: RuntimeNodeId,
        label: String,
        operation: BackendOperation,
        intent: UiIntent,
    ) -> bool {
        let target_locator = match &operation {
            BackendOperation::SelectCurrentItem { target_locator, .. } => target_locator,
            BackendOperation::SelectCurrentTableRow {
                target_cell_locator,
                ..
            } => target_cell_locator,
            BackendOperation::SwitchCurrentPage { target_locator, .. } => target_locator,
            _ => return false,
        }
        .clone();
        let authority = match OperationAuthority::capture(
            &self.runtime,
            &self.application_locator,
            runtime_id,
            &target_locator,
            &self.cache,
            &self.scopes,
        ) {
            Ok(authority) => authority,
            Err(outcome) => {
                self.status = transition_status(outcome, &label, intent);
                return false;
            }
        };
        if let Err(outcome) =
            authority.validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
        {
            self.status = transition_status(outcome, &label, intent);
            return false;
        }
        if let Err(outcome) = self.validate_current_selection_operation(&operation) {
            self.status = transition_status(outcome, &label, intent);
            return false;
        }

        let cancellation = crate::modality::CancellationToken::default();
        let ticket = match self.runtime.begin(
            crate::runtime::OperationKind::TransitionObservation,
            cancellation,
        ) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.status = error.to_string();
                return false;
            }
        };
        let invocation = match &operation {
            BackendOperation::SelectCurrentItem {
                collection_locator,
                target_locator,
                target_role,
                action,
            } => {
                self.backend
                    .select_current_item(
                        collection_locator,
                        target_locator,
                        target_role,
                        action.as_ref().map(|action| action.name.as_str()),
                    )
                    .await
            }
            BackendOperation::SelectCurrentTableRow {
                table_locator,
                target_cell_locator,
            } => {
                self.backend
                    .select_current_table_row(table_locator, target_cell_locator)
                    .await
            }
            BackendOperation::SwitchCurrentPage {
                tab_list_locator,
                target_locator,
                action,
            } => {
                self.backend
                    .switch_current_page(
                        tab_list_locator,
                        target_locator,
                        action.as_ref().map(|action| action.name.as_str()),
                    )
                    .await
            }
            _ => unreachable!("selection helper requires a selection operation"),
        };
        let mutation = match invocation {
            Ok(mutation) => mutation,
            Err(error) => {
                if let Err(completion) = self.runtime.complete(&ticket) {
                    tracing::debug!(
                        ?completion,
                        "retired selection invocation result discarded before publication"
                    );
                    return false;
                }
                let (status, refresh) = selection_operation_error_status(&error);
                self.status = status;
                if refresh {
                    self.full_reload(Some(self.status.clone())).await;
                }
                return false;
            }
        };

        let deadline = Instant::now() + self.settle_delay;
        let mut authoritative_checks = 0_u32;
        let mut event_wakeups = 0_u32;
        let outcome = loop {
            if let Err(outcome) =
                authority.validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
            {
                break outcome;
            }
            if let Err(outcome) = self.validate_current_selection_operation(&operation) {
                break outcome;
            }
            authoritative_checks = authoritative_checks.saturating_add(1);
            let verification = match &operation {
                BackendOperation::SelectCurrentItem {
                    collection_locator,
                    target_locator,
                    target_role,
                    action,
                } => {
                    self.backend
                        .current_item_is_selected(
                            collection_locator,
                            target_locator,
                            target_role,
                            action.is_some(),
                        )
                        .await
                }
                BackendOperation::SelectCurrentTableRow {
                    table_locator,
                    target_cell_locator,
                } => {
                    self.backend
                        .current_table_row_is_selected(table_locator, target_cell_locator)
                        .await
                }
                BackendOperation::SwitchCurrentPage {
                    tab_list_locator,
                    target_locator,
                    action,
                } => {
                    self.backend
                        .current_page_tab_is_current(
                            tab_list_locator,
                            target_locator,
                            action.is_some(),
                        )
                        .await
                }
                _ => unreachable!("selection helper requires a selection operation"),
            };
            match verification {
                Ok(true) => break TransitionOutcome::Confirmed,
                Ok(false) => {}
                Err(error) if selection_error_is_stale(&error) => break TransitionOutcome::Stale,
                Err(error) if selection_error_is_ambiguous(&error) => {
                    break TransitionOutcome::Ambiguous;
                }
                Err(error) => {
                    if let Err(completion) = self.runtime.complete(&ticket) {
                        tracing::debug!(
                            ?completion,
                            "retired selection verification result discarded before publication"
                        );
                        return false;
                    }
                    let (status, refresh) = selection_operation_error_status(&error);
                    self.status = status;
                    if refresh {
                        self.full_reload(Some(self.status.clone())).await;
                    }
                    return false;
                }
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || mutation.already_selected {
                break TransitionOutcome::Timeout;
            }
            match tokio::time::timeout(remaining, self.event_subscription.recv()).await {
                Ok(Some(EventDelivery::Event(first))) => {
                    event_wakeups = event_wakeups.saturating_add(1);
                    let batch_window = Duration::from_millis(40)
                        .min(deadline.saturating_duration_since(Instant::now()));
                    if !batch_window.is_zero() {
                        tokio::time::sleep(batch_window).await;
                    }
                    let mut events = vec![first];
                    while let Ok(event) = self.event_subscription.try_recv() {
                        events.push(event);
                    }
                    self.apply_event_batch(events, None).await;
                }
                Ok(Some(EventDelivery::ResyncRequired { dropped })) => {
                    event_wakeups = event_wakeups.saturating_add(1);
                    self.resynchronize_after_overflow(dropped).await;
                }
                Ok(None) => {
                    self.event_stream_available = false;
                    break TransitionOutcome::ApplicationGone;
                }
                Err(_) => {
                    // The deadline performs one final fresh authoritative read;
                    // elapsed time itself never establishes success.
                }
            }
        };
        if let Err(completion) = self.runtime.complete(&ticket) {
            tracing::debug!(
                ?completion,
                ?outcome,
                "retired selection outcome discarded before publication"
            );
            return false;
        }
        tracing::debug!(
            target: "gui2tui::product",
            ?outcome,
            ?mutation.address,
            already_selected = mutation.already_selected,
            authoritative_checks,
            event_wakeups,
            "current semantic target observation completed"
        );
        let status = transition_status(outcome, &label, intent);
        if outcome != TransitionOutcome::ApplicationGone {
            self.full_reload(Some(status)).await;
        } else {
            self.status = status;
        }
        outcome == TransitionOutcome::Confirmed
    }

    fn validate_current_selection_operation(
        &self,
        operation: &BackendOperation,
    ) -> Result<(), TransitionOutcome> {
        match operation {
            BackendOperation::SelectCurrentItem {
                collection_locator,
                target_locator,
                target_role,
                action,
            } => {
                let collection_id = self
                    .cache
                    .runtime_id(collection_locator)
                    .ok_or(TransitionOutcome::Stale)?;
                let target_id = self
                    .cache
                    .runtime_id(target_locator)
                    .ok_or(TransitionOutcome::Stale)?;
                let collection = self
                    .cache
                    .node(collection_id)
                    .ok_or(TransitionOutcome::Stale)?;
                let target = self.cache.node(target_id).ok_or(TransitionOutcome::Stale)?;
                let operation_still_advertised = action.as_ref().map_or_else(
                    || {
                        let required_capability = if target.role == SemanticRole::ListItem {
                            SemanticCapability::SelectCurrentChild
                        } else {
                            SemanticCapability::SelectChildren
                        };
                        collection.capabilities.contains(&required_capability)
                    },
                    |action| target.actions.contains(action),
                );
                if (target.role == SemanticRole::ListItem && collection.role != SemanticRole::List)
                    || target.role != *target_role
                    || target.parent != Some(collection_id)
                    || !operation_still_advertised
                    || !self.scopes.allows_node(collection_id)
                    || !self.scopes.allows_node(target_id)
                {
                    return Err(TransitionOutcome::Stale);
                }
                Ok(())
            }
            BackendOperation::SelectCurrentTableRow {
                table_locator,
                target_cell_locator,
            } => {
                let table_id = self
                    .cache
                    .runtime_id(table_locator)
                    .ok_or(TransitionOutcome::Stale)?;
                let target_id = self
                    .cache
                    .runtime_id(target_cell_locator)
                    .ok_or(TransitionOutcome::Stale)?;
                let table = self.cache.node(table_id).ok_or(TransitionOutcome::Stale)?;
                let target = self.cache.node(target_id).ok_or(TransitionOutcome::Stale)?;
                let mut ancestor = target.parent;
                let mut belongs_to_table = false;
                for _ in 0..64 {
                    let Some(candidate) = ancestor else { break };
                    if candidate == table_id {
                        belongs_to_table = true;
                        break;
                    }
                    ancestor = self.cache.node(candidate).and_then(|node| node.parent);
                }
                if table.role != SemanticRole::Table
                    || target.role != SemanticRole::Cell
                    || !table
                        .capabilities
                        .contains(&SemanticCapability::SelectCurrentTableRow)
                    || !belongs_to_table
                    || !self.scopes.allows_node(table_id)
                    || !self.scopes.allows_node(target_id)
                {
                    return Err(TransitionOutcome::Stale);
                }
                Ok(())
            }
            BackendOperation::SwitchCurrentPage {
                tab_list_locator,
                target_locator,
                action,
            } => {
                let tab_list_id = self
                    .cache
                    .runtime_id(tab_list_locator)
                    .ok_or(TransitionOutcome::Stale)?;
                let target_id = self
                    .cache
                    .runtime_id(target_locator)
                    .ok_or(TransitionOutcome::Stale)?;
                let tab_list = self
                    .cache
                    .node(tab_list_id)
                    .ok_or(TransitionOutcome::Stale)?;
                let target = self.cache.node(target_id).ok_or(TransitionOutcome::Stale)?;
                let operation_still_advertised = action.as_ref().map_or_else(
                    || {
                        tab_list
                            .capabilities
                            .contains(&SemanticCapability::SelectChildren)
                    },
                    |action| target.actions.contains(action),
                );
                let multiselectable = tab_list.states.iter().chain(&target.states).any(
                    |state| matches!(state, SemanticState::Other(value) if value == "multiselectable"),
                );
                if tab_list.role != SemanticRole::TabList
                    || target.role != SemanticRole::Tab
                    || target.parent != Some(tab_list_id)
                    || !operation_still_advertised
                    || multiselectable
                    || !self.scopes.allows_node(tab_list_id)
                    || !self.scopes.allows_node(target_id)
                {
                    return Err(TransitionOutcome::Stale);
                }
                Ok(())
            }
            _ => Err(TransitionOutcome::Ambiguous),
        }
    }

    async fn invoke_action_with_transition(
        &mut self,
        runtime_id: RuntimeNodeId,
        intent: UiIntent,
        locator: BackendLocator,
        action: SemanticAction,
        label: String,
    ) -> bool {
        let key = locator.encode();
        let before = self
            .changes
            .target_description(&key)
            .map(|(scope, text)| (scope.to_owned(), text.to_owned()));
        let accepted = self
            .invoke_and_observe_transition(runtime_id, intent, locator, action, label)
            .await;
        if accepted {
            if let (Some((scope, old)), Some((current_scope, new))) =
                (before, self.changes.target_description(&key))
            {
                if scope == current_scope && old != new {
                    let inline = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
                    self.changes.receipts.push(format!(
                        "AX #{runtime_id} description: {} → {}",
                        inline(&old),
                        inline(new)
                    ));
                }
            }
        }
        accepted
    }

    async fn invoke_and_observe_transition(
        &mut self,
        runtime_id: RuntimeNodeId,
        intent: UiIntent,
        locator: BackendLocator,
        action: SemanticAction,
        label: String,
    ) -> bool {
        let source = format!("{} · {}", self.receipt_target(runtime_id), action.name);
        self.changes.receipts.clear();
        let authority = match OperationAuthority::capture(
            &self.runtime,
            &self.application_locator,
            runtime_id,
            &locator,
            &self.cache,
            &self.scopes,
        ) {
            Ok(authority) => authority,
            Err(outcome) => {
                self.status = transition_status(outcome, &label, intent);
                return false;
            }
        };
        if let Err(outcome) =
            authority.validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
        {
            self.status = transition_status(outcome, &label, intent);
            return false;
        }
        if matches!(intent, UiIntent::Expand | UiIntent::Collapse) {
            let desired_expanded = intent == UiIntent::Expand;
            let fresh = match self.backend.refresh_node(&locator, false).await {
                Ok(node) => node,
                Err(_) => {
                    self.full_reload(None).await;
                    self.status = transition_status(TransitionOutcome::Stale, &label, intent);
                    return false;
                }
            };
            let still_expandable = fresh
                .states
                .iter()
                .any(|state| matches!(state, SemanticState::Other(value) if value == "expandable"));
            let action_still_matches = resolve_action(&fresh.role, &fresh.actions, intent)
                .is_ok_and(|current| current.name.eq_ignore_ascii_case(&action.name));
            let current_expanded = fresh.states.contains(&SemanticState::Expanded);
            if self.cache.refresh_node(fresh).is_err() {
                self.full_reload(None).await;
                self.status = transition_status(TransitionOutcome::Stale, &label, intent);
                return false;
            }
            self.rebuild_view_preserving_focus().await;
            if let Err(outcome) =
                authority.validate_before_invocation(&self.runtime, &self.cache, &self.scopes)
            {
                self.status = transition_status(outcome, &label, intent);
                return false;
            }
            if current_expanded == desired_expanded {
                let status = transition_status(TransitionOutcome::Confirmed, &label, intent);
                self.full_reload(Some(status)).await;
                return true;
            }
            if !still_expandable || !action_still_matches {
                self.status = transition_status(TransitionOutcome::Stale, &label, intent);
                return false;
            }
        }

        // Generic activation has no promised effect. In particular an effect
        // observation deadline must not cancel a still-pending public delivery.
        let condition = if matches!(intent, UiIntent::Activate | UiIntent::OpenMenu) {
            None
        } else {
            TransitionCondition::for_action(intent, runtime_id, &self.cache, &self.scopes)
        };
        let cancellation = crate::modality::CancellationToken::default();
        let ticket = match self.runtime.begin(
            crate::runtime::OperationKind::TransitionObservation,
            cancellation.clone(),
        ) {
            Ok(ticket) => ticket,
            Err(error) => {
                self.status = error.to_string();
                return false;
            }
        };

        let graph_action = match self
            .changes
            .begin_operation(&locator.encode(), &action.name)
        {
            Ok(id) => id,
            Err(error) => {
                let _ = self.runtime.complete(&ticket);
                self.status = format!("Not attempted: relation checkpoint failed: {error}");
                return false;
            }
        };
        let Some(condition) = condition else {
            let result = self.backend.do_action_by_name(&locator, &action.name).await;
            if let Err(completion) = self.runtime.complete(&ticket) {
                tracing::debug!(
                    ?completion,
                    "retired action result discarded before publication"
                );
                return false;
            }
            return match result {
                Ok(_) => {
                    self.changes.receipts = vec![format!("Delivered; effect unknown · {source}")];
                    self.changes.finish_operation(graph_action, "accepted");
                    self.full_reload(None).await;
                    self.status =
                        transition_status(TransitionOutcome::Unverifiable, &label, intent);
                    tracing::debug!(
                        target: "gui2tui::product",
                        outcome = ?TransitionOutcome::Unverifiable,
                        condition = "unavailable",
                        authoritative_checks = 1_u32,
                        event_wakeups = 0_u32,
                        invocation_wakeups = 1_u32,
                        "semantic transition observation completed"
                    );
                    true
                }
                Err(error) => {
                    self.changes.finish_operation(graph_action, "unknown");
                    let (status, refresh) = operation_error_status(&error);
                    self.status = status;
                    if refresh {
                        self.full_reload(Some(self.status.clone())).await;
                    }
                    false
                }
            };
        };

        let condition_kind = condition.kind();
        let observation =
            TransitionObservation::new(authority, condition, self.settle_delay, cancellation);
        let mut invocation = {
            let backend = self.backend.clone();
            let locator = locator.clone();
            tokio::spawn(async move { backend.do_action_by_name(&locator, &action.name).await })
        };
        let result = self
            .observe_transition_action(&observation, &mut invocation)
            .await;
        if !invocation.is_finished() {
            // The public call may remain blocked until a newly opened modal is
            // closed. Once fresh semantics confirm the transition, its return
            // value is no longer authoritative and the bounded client wait can
            // be retired without affecting the GUI-owned surface.
            invocation.abort();
        }
        if let Err(completion) = self.runtime.complete(&ticket) {
            tracing::debug!(
                ?completion,
                outcome = ?result.report.outcome,
                "retired transition result discarded before publication"
            );
            return false;
        }

        tracing::debug!(
            target: "gui2tui::product",
            outcome = ?result.report.outcome,
            condition = condition_kind,
            authoritative_checks = result.report.authoritative_checks,
            event_wakeups = result.report.event_wakeups,
            invocation_wakeups = result.report.invocation_wakeups,
            "semantic transition observation completed"
        );
        self.changes.finish_operation(
            graph_action,
            if result.invocation_accepted {
                "accepted"
            } else {
                "unknown"
            },
        );
        if let Some(error) = result.rejection {
            self.changes.finish_operation(graph_action, "unknown");
            let (status, refresh) = operation_error_status(&error);
            self.status = status;
            if refresh {
                self.full_reload(Some(self.status.clone())).await;
            }
            return false;
        }
        if result.report.outcome != TransitionOutcome::ApplicationGone {
            let status = transition_status(result.report.outcome, &label, intent);
            self.changes.receipts = vec![format!("{status} · {source}")];
            if matches!(intent, UiIntent::Expand | UiIntent::Collapse) {
                self.full_reload(Some(status)).await;
            } else {
                self.status = status;
            }
        }
        if matches!(intent, UiIntent::Expand | UiIntent::Collapse) {
            result.report.outcome == TransitionOutcome::Confirmed
        } else {
            result.invocation_accepted || result.report.outcome == TransitionOutcome::Confirmed
        }
    }

    async fn observe_transition_action(
        &mut self,
        observation: &TransitionObservation,
        invocation: &mut tokio::task::JoinHandle<Result<SemanticAction, BackendError>>,
    ) -> ActionObservationResult {
        let mut authoritative_checks = 1_u32;
        let mut event_wakeups = 0_u32;
        let mut invocation_wakeups = 0_u32;
        let mut invocation_accepted = false;
        let mut invocation_pending = true;

        let initial = self.evaluate_transition_authoritatively(observation).await;
        if let Some(outcome) = terminal_transition_outcome(initial) {
            return ActionObservationResult {
                report: TransitionObservation::report(
                    outcome,
                    authoritative_checks,
                    event_wakeups,
                    invocation_wakeups,
                ),
                invocation_accepted,
                rejection: None,
            };
        }
        loop {
            let remaining = observation.remaining();
            if remaining.is_zero() {
                authoritative_checks = authoritative_checks.saturating_add(1);
                let final_state = self.evaluate_transition_authoritatively(observation).await;
                let outcome =
                    terminal_transition_outcome(final_state).unwrap_or(TransitionOutcome::Timeout);
                return ActionObservationResult {
                    report: TransitionObservation::report(
                        outcome,
                        authoritative_checks,
                        event_wakeups,
                        invocation_wakeups,
                    ),
                    invocation_accepted,
                    rejection: None,
                };
            }

            tokio::select! {
                biased;
                joined = &mut *invocation, if invocation_pending => {
                    invocation_pending = false;
                    invocation_wakeups = invocation_wakeups.saturating_add(1);
                    match joined {
                        Ok(Ok(_)) => invocation_accepted = true,
                        Ok(Err(error)) => {
                            return ActionObservationResult {
                                report: TransitionObservation::report(
                                    TransitionOutcome::Unverifiable,
                                    authoritative_checks,
                                    event_wakeups,
                                    invocation_wakeups,
                                ),
                                invocation_accepted,
                                rejection: Some(error),
                            };
                        }
                        Err(_) => {
                            return ActionObservationResult {
                                report: TransitionObservation::report(
                                    TransitionOutcome::Unverifiable,
                                    authoritative_checks,
                                    event_wakeups,
                                    invocation_wakeups,
                                ),
                                invocation_accepted,
                                rejection: None,
                            };
                        }
                    }
                    authoritative_checks = authoritative_checks.saturating_add(1);
                    let evaluation = self.evaluate_transition_authoritatively(observation).await;
                    if let Some(outcome) = terminal_transition_outcome(evaluation) {
                        return ActionObservationResult {
                            report: TransitionObservation::report(
                                outcome,
                                authoritative_checks,
                                event_wakeups,
                                invocation_wakeups,
                            ),
                            invocation_accepted,
                            rejection: None,
                        };
                    }
                }
                delivery = self.event_subscription.recv(), if self.event_stream_available => {
                    let Some(delivery) = delivery else {
                        self.event_stream_available = false;
                        self.handle_event_stream_closed().await;
                        authoritative_checks = authoritative_checks.saturating_add(1);
                        let final_state = observation.evaluate(
                            &self.runtime,
                            &self.cache,
                            &self.scopes,
                        );
                        let outcome = terminal_transition_outcome(final_state)
                            .unwrap_or(TransitionOutcome::ApplicationGone);
                        return ActionObservationResult {
                            report: TransitionObservation::report(
                                outcome,
                                authoritative_checks,
                                event_wakeups,
                                invocation_wakeups,
                            ),
                            invocation_accepted,
                            rejection: None,
                        };
                    };
                    // An application-exit event may race the operation's
                    // observer. Retire the exact captured application before
                    // applying that event, because event handling may perform
                    // a broader refresh that is no longer authorized for this
                    // operation generation.
                    self.check_application_available().await;
                    if let Some(evaluation) = observation.authority_evaluation(&self.runtime) {
                        authoritative_checks = authoritative_checks.saturating_add(1);
                        let outcome = terminal_transition_outcome(evaluation)
                            .unwrap_or(TransitionOutcome::ApplicationGone);
                        return ActionObservationResult {
                            report: TransitionObservation::report(
                                outcome,
                                authoritative_checks,
                                event_wakeups,
                                invocation_wakeups,
                            ),
                            invocation_accepted,
                            rejection: None,
                        };
                    }
                    let event_processing = async {
                        match delivery {
                            EventDelivery::Event(first) => {
                                event_wakeups = event_wakeups.saturating_add(1);
                                let batch_window =
                                    Duration::from_millis(40).min(observation.remaining());
                                if !batch_window.is_zero() {
                                    tokio::time::sleep(batch_window).await;
                                }
                                let mut events = vec![first];
                                while let Ok(event) = self.event_subscription.try_recv() {
                                    events.push(event);
                                }
                                if let Some(EventDelivery::ResyncRequired { dropped }) =
                                    self.event_subscription.take_resync()
                                {
                                    self.resynchronize_after_overflow(dropped).await;
                                } else {
                                    self.apply_event_batch(events, None).await;
                                }
                            }
                            EventDelivery::ResyncRequired { dropped } => {
                                event_wakeups = event_wakeups.saturating_add(1);
                                self.resynchronize_after_overflow(dropped).await;
                            }
                        }
                    };
                    if tokio::time::timeout(observation.remaining(), event_processing)
                        .await
                        .is_err()
                    {
                        self.check_application_available().await;
                        authoritative_checks = authoritative_checks.saturating_add(1);
                        let evaluation = observation.evaluate(
                            &self.runtime,
                            &self.cache,
                            &self.scopes,
                        );
                        let outcome = terminal_transition_outcome(evaluation)
                            .unwrap_or(TransitionOutcome::Timeout);
                        return ActionObservationResult {
                            report: TransitionObservation::report(
                                outcome,
                                authoritative_checks,
                                event_wakeups,
                                invocation_wakeups,
                            ),
                            invocation_accepted,
                            rejection: None,
                        };
                    }
                    authoritative_checks = authoritative_checks.saturating_add(1);
                    let evaluation = self.evaluate_transition_authoritatively(observation).await;
                    if let Some(outcome) = terminal_transition_outcome(evaluation) {
                        return ActionObservationResult {
                            report: TransitionObservation::report(
                                outcome,
                                authoritative_checks,
                                event_wakeups,
                                invocation_wakeups,
                            ),
                            invocation_accepted,
                            rejection: None,
                        };
                    }
                    tracing::debug!(
                        target: "gui2tui::product",
                        "semantic transition event batch settled without confirmation"
                    );
                }
                _ = tokio::time::sleep(remaining) => {
                    authoritative_checks = authoritative_checks.saturating_add(1);
                    let final_state = self.evaluate_transition_authoritatively(observation).await;
                    let outcome = terminal_transition_outcome(final_state)
                        .unwrap_or(TransitionOutcome::Timeout);
                    return ActionObservationResult {
                        report: TransitionObservation::report(
                            outcome,
                            authoritative_checks,
                            event_wakeups,
                            invocation_wakeups,
                        ),
                        invocation_accepted,
                        rejection: None,
                    };
                }
            }
        }
    }

    async fn evaluate_transition_authoritatively(
        &mut self,
        observation: &TransitionObservation,
    ) -> TransitionEvaluation {
        if let Some(evaluation) = observation.authority_evaluation(&self.runtime) {
            return evaluation;
        }
        // The observer owns the mutable application while a backend action is
        // in flight, so the outer runtime liveness tick cannot retire a dead
        // application concurrently. Reuse the exact selected-application
        // locator probe here before any potentially broad fresh read. A
        // same-named replacement cannot satisfy this check.
        self.check_application_available().await;
        if let Some(evaluation) = observation.authority_evaluation(&self.runtime) {
            return evaluation;
        }
        // Event-applied cache state is never sufficient for confirmation.
        // Every decision below follows a fresh backend read at the condition's
        // narrowest safe refresh boundary.
        match observation.condition().refresh_kind() {
            ConditionRefresh::ExactNode => {
                let locator = observation
                    .condition()
                    .exact_locator()
                    .expect("exact-node transition condition has locator")
                    .clone();
                match tokio::time::timeout(
                    self.backend.operation_timeout(),
                    self.backend.refresh_node(&locator, false),
                )
                .await
                {
                    Ok(Ok(node)) => {
                        if self.cache.refresh_node(node).is_ok() {
                            self.rebuild_view_preserving_focus().await;
                        } else {
                            self.full_reload(None).await;
                        }
                    }
                    Ok(Err(_)) => return TransitionEvaluation::Stale,
                    Err(_) => return TransitionEvaluation::Pending,
                }
            }
            ConditionRefresh::FullApplication => self.full_reload(None).await,
        }
        observation.evaluate(&self.runtime, &self.cache, &self.scopes)
    }

    async fn update_from_action_events(&mut self, success_status: String) {
        let first =
            match tokio::time::timeout(self.settle_delay, self.event_subscription.recv()).await {
                Ok(Some(EventDelivery::Event(event))) => event,
                Ok(Some(EventDelivery::ResyncRequired { dropped })) => {
                    self.resynchronize_after_overflow(dropped).await;
                    return;
                }
                _ => {
                    self.full_reload(Some(format!(
                        "Full refresh fallback: no related AT-SPI event after {success_status}"
                    )))
                    .await;
                    return;
                }
            };
        tokio::time::sleep(Duration::from_millis(40)).await;
        let mut events = vec![first];
        while let Ok(event) = self.event_subscription.try_recv() {
            events.push(event);
        }
        if let Some(EventDelivery::ResyncRequired { dropped }) =
            self.event_subscription.take_resync()
        {
            self.resynchronize_after_overflow(dropped).await;
            return;
        }
        self.apply_event_batch(events, Some(success_status)).await;
    }

    pub async fn next_event(&mut self) -> Option<EventDelivery> {
        if !self.event_stream_available {
            return std::future::pending().await;
        }
        let event = self.event_subscription.recv().await;
        if event.is_none() {
            self.event_stream_available = false;
        }
        event
    }

    pub async fn handle_event_stream_closed(&mut self) {
        if !self.application_available {
            return;
        }
        self.runtime.record_backend_loss();
        self.application_gone().await;
        self.backend_available = false;
        self.status = crate::runtime::RuntimeError::BackendUnavailable.to_string();
        self.reconnect_backend().await;
    }

    async fn reconnect_backend(&mut self) {
        let timeout = self.backend.operation_timeout();
        for delay in [100_u64, 200, 400, 800] {
            self.runtime.record_backend_reconnect_attempt();
            tokio::time::sleep(Duration::from_millis(delay)).await;
            let Ok(backend) = DesktopBackend::connect(timeout).await else {
                continue;
            };
            let Ok(applications) = backend.applications().await else {
                continue;
            };
            self.backend = backend;
            self.backend_available = true;
            self.application_available = false;
            self.event_stream_available = false;
            self.runtime.record_backend_reconnect();
            self.status = if self.application_locked {
                "Accessibility connection restored. Reopen the terminal to reconnect to the selected application."
                    .into()
            } else if applications.is_empty() {
                "Accessibility connection restored; no current applications are available. Press b or F5 to choose after one appears."
                    .into()
            } else {
                "Accessibility connection restored; choose a current application with b or F5."
                    .into()
            };
            tracing::debug!(
                target: "gui2tui::product",
                applications = applications.len(),
                status = %self.runtime_status(),
                "transport restored without semantic reauthorization"
            );
            return;
        }
        self.event_stream_available = false;
        self.status =
            "Desktop accessibility service unavailable. Existing view is read-only. F5: retry; b: applications; d: diagnostics; q: quit."
                .into();
        tracing::debug!(
            target: "gui2tui::product",
            status = %self.runtime_status(),
            "bounded transport recovery exhausted"
        );
    }

    /// Cheap lifecycle check used by the terminal loop and operation observer.
    /// It never walks an application tree: the exact locator owner is checked
    /// first, then the selected root is verified in the desktop registry.
    pub async fn check_application_available(&mut self) {
        if !self.application_available {
            return;
        }
        match self
            .backend
            .locator_owner_available(&self.application_locator)
            .await
        {
            Ok(false) => {
                self.application_gone().await;
                return;
            }
            Ok(true) => {}
            Err(error) => {
                tracing::debug!(%error, "exact application owner liveness probe failed");
                return;
            }
        }
        let alive = match self.backend.applications().await {
            Ok(applications) => applications
                .iter()
                .any(|application| application.backend_locator == self.application_locator),
            // A transient registry failure is not evidence that the GUI has
            // exited.  The event stream and subsequent polls can still recover.
            Err(error) => {
                tracing::debug!(%error, "application liveness probe failed");
                return;
            }
        };
        if !alive {
            self.application_gone().await;
        }
    }

    pub async fn apply_external_delivery(&mut self, delivery: EventDelivery) {
        if !self.application_available {
            return;
        }
        let first = match delivery {
            EventDelivery::Event(event) => event,
            EventDelivery::ResyncRequired { dropped } => {
                self.resynchronize_after_overflow(dropped).await;
                return;
            }
        };
        tokio::time::sleep(Duration::from_millis(40)).await;
        let mut events = vec![first];
        while let Ok(event) = self.event_subscription.try_recv() {
            events.push(event);
        }
        if let Some(EventDelivery::ResyncRequired { dropped }) =
            self.event_subscription.take_resync()
        {
            self.resynchronize_after_overflow(dropped).await;
            return;
        }
        self.apply_event_batch(events, None).await;
    }

    async fn resynchronize_after_overflow(&mut self, dropped: u64) {
        // Discard the incomplete pre-overflow prefix. The full bootstrap below
        // becomes the new baseline; events arriving during it remain buffered.
        // Do not use the event service's Cache as the correctness source here:
        // the missing prefix can include the removal that would have evicted a
        // destroyed surface from that cache. A bounded public Accessible walk
        // re-establishes current tree membership independently of lost events.
        while self.event_subscription.try_recv().is_ok() {}
        self.status =
            format!("Event overflow detected ({dropped} dropped); resynchronizing semantic tree");
        self.full_reload(Some(format!(
            "Semantic tree resynchronized after event overflow ({dropped} dropped)"
        )))
        .await;
        let mut total_dropped = dropped;
        let overlapping = if let Some(EventDelivery::ResyncRequired { dropped }) =
            self.event_subscription.take_resync()
        {
            total_dropped = total_dropped.saturating_add(dropped);
            // A distinct flood overlapped the resync. Coalesce it into one more
            // correctness baseline rather than replaying an incomplete suffix.
            while self.event_subscription.try_recv().is_ok() {}
            self.full_reload(Some(format!(
                "Semantic tree resynchronized after overlapping overflow ({dropped} dropped)"
            )))
            .await;
            true
        } else {
            let mut events = Vec::new();
            while let Ok(event) = self.event_subscription.try_recv() {
                events.push(event);
            }
            if !events.is_empty() {
                // These events only prove that the tree may have changed
                // during the first walk. A second bounded walk establishes a
                // final current baseline without replaying stale structural
                // events across that baseline.
                self.full_reload(Some(format!(
                    "Re-read semantics after {} events received during resync",
                    events.len()
                )))
                .await;
            }
            false
        };
        tracing::debug!(
            target: "gui2tui::product",
            total_dropped,
            overlapping,
            cache_nodes = self.cache.node_count(),
            active_scope = %self.scopes.active(),
            status = %self.runtime_status(),
            "event overflow converged through fresh semantic resynchronization"
        );
    }

    async fn apply_event_batch(
        &mut self,
        mut events: Vec<NormalizedEvent>,
        success_status: Option<String>,
    ) {
        let started = Instant::now();
        if let Some(session) = self.edit_session.as_mut()
            && !session.commit_pending
            && events.iter().any(|event| {
                (event_targets(event, &session.backend_locator)
                    || event_targets(event, &session.readback_locator))
                    && event_is_text_value_change(event)
            })
        {
            session.mark_external_change();
        }
        if let Some(search) = self
            .content_view
            .as_mut()
            .and_then(|view| view.full_search.as_mut())
        {
            for event in &events {
                if let Some(source) = self.cache.runtime_id(event.source()) {
                    search.invalidate_source(source);
                    if source == search.root
                        && matches!(
                            event,
                            NormalizedEvent::ChildrenChanged { .. }
                                | NormalizedEvent::WindowDestroyed { .. }
                        )
                    {
                        search.cancel();
                    }
                }
            }
        }
        for event in &events {
            self.content.invalidate_event(&self.cache, event);
        }
        let raw_count = events.len();
        // Cache Add/Remove reports cache residency. A bootstrap (especially a
        // recursive walk) can itself populate the toolkit cache, so replaying
        // an Add for an object already present in our semantic baseline is a
        // no-op. Likewise, removing an object we never owned cannot stale us.
        events.retain(|event| event_requires_refresh(&self.cache, event));
        if events.is_empty() {
            if let Some(status) = success_status {
                self.status = format!(
                    "{status} — events={raw_count} cache-residency events already reflected; full_snapshots={}",
                    self.cache.full_snapshot_count()
                );
            }
            return;
        }
        let mut scopes = coalesce_dirty_scopes(&events);
        let has_structural_refresh = scopes
            .iter()
            .any(|scope| matches!(scope, DirtyScope::Subtree(_)));
        // A toolkit can emit state/property echoes for transient descendants
        // immediately before or after the parent's ChildrenChanged signal.
        // Refresh the structural baseline first so those node echoes are
        // interpreted against the current tree, not the tree from the start
        // of the burst.
        scopes.sort_by_key(|scope| match scope {
            DirtyScope::Subtree(_) => 0,
            DirtyScope::Node(_) => 1,
            DirtyScope::Application => 2,
        });
        let dirty_count = scopes.len();
        let mut refreshed_nodes = 0_usize;
        let mut reconciled = 0_usize;
        let mut reconciled_ids = Vec::new();
        let mut new_ids = 0_usize;
        let mut removed_ids = 0_usize;
        for scope in scopes {
            let result = match scope {
                DirtyScope::Node(locator) => match self.backend.refresh_node(&locator, false).await
                {
                    Ok(node) => {
                        refreshed_nodes += 1;
                        self.cache.refresh_node(node).map(|_| ())
                    }
                    Err(_error)
                        if has_structural_refresh && self.cache.runtime_id(&locator).is_none() =>
                    {
                        // The preceding subtree refresh proved that this
                        // transient source no longer belongs to the semantic
                        // tree. Its trailing state/property event is stale,
                        // not evidence that the whole application is corrupt.
                        Ok(())
                    }
                    Err(error) => {
                        self.full_reload(Some(format!(
                            "Full refresh fallback: node refresh failed: {error}"
                        )))
                        .await;
                        return;
                    }
                },
                DirtyScope::Subtree(locator) => {
                    match self
                        .backend
                        .refresh_subtree(&locator, self.inspect_options)
                        .await
                    {
                        Ok(node) => {
                            refreshed_nodes += semantic_node_count(&node);
                            self.cache.replace_subtree(&locator, node).map(|report| {
                                reconciled += report.locator_reconciled;
                                reconciled_ids.extend(report.reconciled_runtime_ids);
                                new_ids += report.new_runtime_ids;
                                removed_ids += report.removed_runtime_ids;
                            })
                        }
                        Err(error) => {
                            self.full_reload(Some(format!(
                                "Full refresh fallback: subtree refresh failed: {error}"
                            )))
                            .await;
                            return;
                        }
                    }
                }
                DirtyScope::Application => {
                    let status = if self.status.starts_with("Value ")
                        || self.status.starts_with("Range edit not confirmed")
                        || self.status.starts_with("Text range verified")
                    {
                        self.status
                            .split(" — ")
                            .next()
                            .unwrap_or(&self.status)
                            .to_owned()
                    } else {
                        "Full refresh fallback: application dirty".to_owned()
                    };
                    self.full_reload(Some(status)).await;
                    return;
                }
            };
            if let Err(error) = result {
                self.full_reload(Some(format!(
                    "Full refresh fallback: cache invariant/update failed: {error}"
                )))
                .await;
                return;
            }
        }
        self.rebuild_view_preserving_focus().await;
        let elapsed = started.elapsed().as_millis();
        let cache_nodes = self.cache.node_count();
        let reconciled_detail = reconciled_ids
            .first()
            .map(|id| format!(" first_reconciled={id}"))
            .unwrap_or_default();
        let retained_status = success_status.or_else(|| {
            (self.status.starts_with("Value ")
                || self.status.starts_with("Range edit not confirmed")
                || self.status.starts_with("Text range verified"))
            .then(|| {
                self.status
                    .split(" — events=")
                    .next()
                    .unwrap_or(&self.status)
                    .to_owned()
            })
        });
        self.status = format!(
            "{} — events={raw_count} dirty={dirty_count} refreshed={refreshed_nodes} nodes cache_nodes={cache_nodes} reconciled={reconciled}{reconciled_detail} new_ids={new_ids} removed_ids={removed_ids} update={elapsed} ms full_snapshots={}",
            retained_status.unwrap_or_else(|| "Live update".to_owned()),
            self.cache.full_snapshot_count()
        );
    }

    async fn rebuild_view_preserving_focus(&mut self) {
        let materialization_started = Instant::now();
        let previous_scope = self.scopes.active();
        let previous_id = self.focus.current();
        let previous_runtime = previous_id
            .and_then(|id| self.scene.element(id))
            .and_then(|element| element.binding.as_ref())
            .map(|binding| binding.runtime_id);
        let previous_locator = previous_id
            .and_then(|id| self.scene.element(id))
            .and_then(|element| element.binding.as_ref())
            .map(|binding| binding.backend_locator.clone());
        if let (Some(scene_id), Some(runtime_id), Some(locator)) =
            (previous_id, previous_runtime, previous_locator.clone())
        {
            self.scope_focus_history.insert(
                previous_scope,
                FocusAnchor {
                    scene_id,
                    runtime_id,
                    locator,
                },
            );
        }
        if let Err(error) =
            enrich_relational_cache(&self.backend, &mut self.cache, self.presentation_mode).await
        {
            self.status = format!("Relation enrichment failed: {error}");
            return;
        }
        qualify_complete_text_capabilities(&self.backend, &mut self.cache).await;
        if let Err(error) = self.rebuild_logical_document().await {
            self.status = format!("Logical document rebuild failed: {error}");
            return;
        }
        let (mut scene, scopes, mut commands, choices) = match build_document_view(
            &self.cache,
            self.presentation_mode,
            self.content.catalog(),
            &self.document,
            &self.scopes,
        ) {
            Ok(view) => view,
            Err(error) => {
                self.status = format!("Contextual scene rebuild failed: {error}");
                return;
            }
        };
        self.refresh_capability_projection(&mut scene, &mut commands, &scopes);
        self.scene = scene;
        self.scene_cache_generation = self.cache.generation();
        self.scopes = scopes;
        self.commands = commands;
        self.choices = choices;
        self.refresh_public_action_palette();
        self.replan_spatial_layout();
        if self.edit_session.as_ref().is_some_and(|session| {
            self.cache
                .node(session.target)
                .is_none_or(|node| node.backend_locator != session.backend_locator)
        }) {
            self.edit_session = None;
            self.status = "Edited control was replaced; edit cancelled".to_owned();
        }
        tracing::debug!(
            cache_nodes = self.cache.node_count(),
            materialization_ms = materialization_started.elapsed().as_secs_f64() * 1000.0,
            "materialized semantic arena for TUI view"
        );
        let restore_anchor = if self.scopes.active() != previous_scope {
            self.scope_focus_history.get(&self.scopes.active()).cloned()
        } else {
            None
        };
        let restore_runtime = restore_anchor
            .as_ref()
            .map(|anchor| anchor.runtime_id)
            .or(previous_runtime);
        let restore_locator = restore_anchor
            .as_ref()
            .map(|anchor| &anchor.locator)
            .or(previous_locator.as_ref());
        self.focus
            .reconcile_identity(&self.scene, restore_runtime, restore_locator);
        self.prune_runtime_history();
        let restored_scene = self.focus.current();
        let restored_runtime = restored_scene
            .and_then(|id| self.scene.element(id))
            .and_then(|element| element.binding.as_ref())
            .map(|binding| binding.runtime_id);
        tracing::debug!(
            previous_scope = %previous_scope,
            active_scope = %self.scopes.active(),
            previous_scene_id = ?previous_id.map(SceneElementId::get),
            previous_runtime_id = ?previous_runtime.map(RuntimeNodeId::get),
            history_scene_id = ?restore_anchor.map(|anchor| anchor.scene_id.get()),
            restored_scene_id = ?restored_scene.map(SceneElementId::get),
            restored_runtime_id = ?restored_runtime.map(RuntimeNodeId::get),
            "restored exact semantic focus after contextual scene rebuild"
        );
        self.ensure_focus_visible();
        if self.content_view.is_some() {
            let mut reader_fallback = false;
            let root_is_live = self
                .content_view
                .as_ref()
                .is_some_and(|view| self.content.model(view.root).is_some());
            if root_is_live {
                if let Some(view) = self.content_view.as_mut()
                    && let Some(model) = self.content.model(view.root)
                    && model.block(view.position).is_none()
                    && let Some(fallback) = model.reading_order().first().copied()
                {
                    view.position = fallback;
                    self.reader_stale_fallbacks += 1;
                    reader_fallback = true;
                }
                self.refresh_content_view().await;
                if reader_fallback {
                    self.status =
                        "Reader target disappeared; moved to first valid semantic block".into();
                }
            } else {
                self.content_view = None;
                self.status = "Document content disappeared; Reader closed".to_owned();
            }
        }
    }

    fn ensure_focus_visible(&mut self) {
        let Some(id) = self.focus.current() else {
            return;
        };
        if let Some((top, height)) = self.scene.row_span(id, self.viewport_width) {
            self.viewport
                .ensure_visible(top, height, self.viewport_height);
        }
    }

    fn scroll_scene(&mut self, delta: i16, pages: bool) {
        let (viewport, content_height, height) = if let Some(inline) = &self.inline_viewport {
            (&mut self.inline_scroll, inline.content_height, inline.height)
        } else {
            (
                &mut self.viewport,
                self.scene.content_height(self.viewport_width),
                self.viewport_height,
            )
        };
        if pages {
            viewport.scroll_pages(delta, content_height, height);
        } else {
            viewport.scroll_lines(delta, content_height, height);
        }
    }

    fn prune_runtime_history(&mut self) {
        self.commands.prune_recency(&mut self.recent_commands);
        prune_scope_focus_history(&mut self.scope_focus_history, &self.scopes, &self.cache);
        tracing::debug!(
            target: "gui2tui::product",
            interaction_scopes = self.scopes.scopes().count(),
            scope_focus_history = self.scope_focus_history.len(),
            current_commands = self.commands.search("", self.scopes.active(), true, &HashMap::new()).len(),
            recent_commands = self.recent_commands.len(),
            "bounded non-authoritative runtime history"
        );
    }

    fn refresh_capability_projection(
        &mut self,
        scene: &mut TuiScene,
        commands: &mut CommandHierarchy,
        scopes: &InteractionScopes,
    ) {
        let Some(generation) = self.runtime.generation() else {
            return;
        };
        self.capability_graph
            .refresh(generation, &self.cache, scopes);
        apply_human_capability_projection(scene, commands, &mut self.capability_graph);
    }

    fn record_recent_command(&mut self, runtime_id: RuntimeNodeId) {
        let uses = self.recent_commands.entry(runtime_id).or_default();
        *uses = uses.saturating_add(1);
        self.commands.prune_recency(&mut self.recent_commands);
    }

    async fn ensure_focused_relations(&mut self) {
        let Some(scene_id) = self.focus.current() else {
            return;
        };
        let Some(element) = self.scene.element(scene_id) else {
            return;
        };
        let schedule = schedule_on_demand_relations(&self.cache, element.sources.clone(), 8);
        if schedule.candidates.is_empty() {
            return;
        }
        let previous_runtime = element.binding.as_ref().map(|binding| binding.runtime_id);
        let previous_locator = element
            .binding
            .as_ref()
            .map(|binding| binding.backend_locator.clone());
        let candidates: Vec<_> = schedule
            .candidates
            .iter()
            .map(|candidate| candidate.runtime_id)
            .collect();
        let metrics = self
            .backend
            .enrich_relations(&mut self.cache, &candidates)
            .await;
        tracing::debug!(
            requested = candidates.len(),
            relation_rpcs = metrics.rpc_count,
            relations = metrics.relations_found,
            relation_ms = metrics.duration.as_secs_f64() * 1000.0,
            "on-demand relation enrichment for focused scene element"
        );
        if metrics.relations_found == 0 {
            return;
        }
        if self.rebuild_logical_document().await.is_err() {
            return;
        }
        let Ok((mut scene, scopes, mut commands, choices)) = build_document_view(
            &self.cache,
            self.presentation_mode,
            self.content.catalog(),
            &self.document,
            &self.scopes,
        ) else {
            return;
        };
        self.refresh_capability_projection(&mut scene, &mut commands, &scopes);
        self.scene = scene;
        self.scene_cache_generation = self.cache.generation();
        self.scopes = scopes;
        self.commands = commands;
        self.choices = choices;
        self.refresh_public_action_palette();
        self.replan_spatial_layout();
        self.focus
            .reconcile_identity(&self.scene, previous_runtime, previous_locator.as_ref());
        self.ensure_focus_visible();
    }

    fn report_unavailable(&mut self, scene_id: SceneElementId) {
        if let Some(element) = self.scene.element(scene_id) {
            self.status = format!(
                "No compatible semantic action for \"{}\"",
                element_label(element)
            );
        }
    }
}

fn capability_effect(observation: &ObservationResult) -> CapabilityEffect {
    if observation.target_became_stale {
        CapabilityEffect::TargetBecameStale
    } else if observation.document_changed {
        CapabilityEffect::DocumentChanged
    } else if observation.window_changed {
        CapabilityEffect::WindowChanged
    } else if observation.value_changed {
        CapabilityEffect::ValueChanged
    } else if observation.state_changed {
        CapabilityEffect::StateChanged
    } else if observation.structure_changed {
        CapabilityEffect::StructureChanged
    } else {
        match observation.status {
            ObservationStatus::NoDetectableChange => CapabilityEffect::NoRelevantEffect,
            ObservationStatus::Timeout => CapabilityEffect::Timeout,
            ObservationStatus::RefreshFailed => CapabilityEffect::UnknownEffect,
            ObservationStatus::Changed => CapabilityEffect::UnknownEffect,
        }
    }
}

fn compress_degradation_lines(lines: Vec<String>) -> Vec<String> {
    const UNAVAILABLE: &str =
        "[text unavailable through the application's accessibility interface]";
    let mut compressed = Vec::with_capacity(lines.len());
    let mut unavailable = 0_usize;
    let flush = |output: &mut Vec<String>, count: &mut usize| {
        if *count == 1 {
            output.push("[… unavailable …]".to_owned());
        } else if *count > 1 {
            output.push(format!("[… {} inaccessible semantic blocks …]", *count));
        }
        *count = 0;
    };
    for line in lines {
        if line.contains(UNAVAILABLE) {
            unavailable = unavailable.saturating_add(1);
        } else {
            flush(&mut compressed, &mut unavailable);
            compressed.push(line);
        }
    }
    flush(&mut compressed, &mut unavailable);
    compressed
}

fn inline_materialization_budget(
    viewport_height: u16,
    viewport_offset: u16,
) -> MaterializationBudget {
    let visible_rows = usize::from(viewport_height.max(1));
    let offset = usize::from(viewport_offset);
    let visible_blocks = visible_rows.saturating_add(offset).clamp(1, 128);
    let lookahead_blocks = visible_rows.div_ceil(3).clamp(1, 16);
    MaterializationBudget {
        visible_blocks,
        lookahead_blocks,
        paragraph_ranges_per_source: visible_blocks.saturating_add(lookahead_blocks).min(128),
    }
}

fn prune_scope_focus_history(
    history: &mut HashMap<InteractionScopeId, FocusAnchor>,
    scopes: &InteractionScopes,
    cache: &SemanticCache,
) {
    history.retain(|scope_id, anchor| {
        scopes.scope(*scope_id).is_some()
            && scopes.scope_for_node(anchor.runtime_id) == Some(*scope_id)
            && cache
                .node(anchor.runtime_id)
                .is_some_and(|node| node.backend_locator == anchor.locator)
    });
}

fn completed_search_status(
    progress: crate::content::SearchProgress,
    result_count: usize,
    cache_bytes: usize,
) -> String {
    let scope = if progress.total_blocks.is_some() {
        "Full search complete"
    } else {
        "Exposed semantic content exhausted (document coverage partial or unknown)"
    };
    format!(
        "{} — {} blocks, {} matches, {} text RPCs, cache={} bytes",
        scope, progress.scanned_blocks, result_count, progress.text_rpcs, cache_bytes
    )
}

#[async_trait(?Send)]
impl SurfaceSnapshotRefresher for TuiApplication {
    async fn refresh_surface_snapshot(&mut self) -> Result<SurfaceSnapshot, String> {
        let generation = self.cache.generation();
        self.full_reload(None).await;
        if self.cache.generation() == generation {
            Err(self.status.clone())
        } else {
            Ok(SurfaceSnapshot::from_cache(&self.cache))
        }
    }
}

impl Drop for TuiApplication {
    fn drop(&mut self) {
        self.modality_cancel.cancel();
        self.modality_progress = None;
        if let Some(task) = self.capture_task.take() {
            task.abort();
        }
        if let Some(task) = self.modality_task.take() {
            task.abort();
        }
    }
}

async fn load_snapshot(
    backend: &DesktopBackend,
    application_locator: &BackendLocator,
    options: InspectOptions,
    strategy: BootstrapStrategy,
) -> Result<crate::backend::BootstrapResult, BackendError> {
    let applications = backend.applications().await?;
    let application = applications
        .iter()
        .find(|application| &application.backend_locator == application_locator)
        .ok_or_else(|| BackendError::ApplicationNotFound(application_locator.encode()))?;
    backend
        .bootstrap_application(application, options, strategy)
        .await
}

fn semantic_node_count(node: &crate::semantic::SemanticNode) -> usize {
    1 + node.children.iter().map(semantic_node_count).sum::<usize>()
}

fn event_requires_refresh(cache: &SemanticCache, event: &NormalizedEvent) -> bool {
    match event {
        NormalizedEvent::CacheAdded { locator } => cache.runtime_id(locator).is_none(),
        NormalizedEvent::CacheRemoved { locator } => cache.runtime_id(locator).is_some(),
        _ => true,
    }
}

fn event_targets(event: &NormalizedEvent, target: &crate::semantic::BackendLocator) -> bool {
    match event {
        NormalizedEvent::NodeStateChanged { locator, .. }
        | NormalizedEvent::NodePropertyChanged { locator, .. }
        | NormalizedEvent::TextChanged { locator, .. }
        | NormalizedEvent::WindowCreated { locator }
        | NormalizedEvent::WindowDestroyed { locator }
        | NormalizedEvent::CacheAdded { locator }
        | NormalizedEvent::CacheRemoved { locator }
        | NormalizedEvent::Unknown { locator, .. } => locator == target,
        NormalizedEvent::ChildrenChanged { parent, .. } => parent == target,
        NormalizedEvent::SelectionChanged { container }
        | NormalizedEvent::ActiveDescendantChanged {
            container,
            descendant: _,
        } => container == target,
    }
}

fn event_is_text_value_change(event: &NormalizedEvent) -> bool {
    match event {
        NormalizedEvent::TextChanged { .. } => true,
        NormalizedEvent::NodePropertyChanged { property, .. } => {
            let property = property.to_ascii_lowercase();
            property.contains("value") || property.contains("text")
        }
        _ => false,
    }
}

#[cfg(test)]
fn discard_target_echoes(
    events: &mut Vec<NormalizedEvent>,
    target: &crate::semantic::BackendLocator,
) {
    events.retain(|event| !event_targets(event, target));
}

fn application_is_gone(error: &BackendError) -> bool {
    matches!(
        error,
        BackendError::NoApplications
            | BackendError::ApplicationNotFound(_)
            | BackendError::ObjectUnavailable(_, _)
    )
}

fn intent_for_element(element: &SceneElement) -> UiIntent {
    if let Some(binding) = &element.binding {
        return binding.default_intent;
    }
    match element.capability() {
        InteractionCapability::Toggle => UiIntent::Toggle,
        InteractionCapability::Select => UiIntent::Select,
        InteractionCapability::Expand => UiIntent::Expand,
        InteractionCapability::Collapse => UiIntent::Collapse,
        InteractionCapability::SwitchPage => UiIntent::SwitchPage,
        InteractionCapability::Choose => UiIntent::BeginChoice,
        InteractionCapability::OpenMenu => UiIntent::OpenMenu,
        InteractionCapability::EditText => UiIntent::BeginEdit,
        InteractionCapability::AdjustValue => UiIntent::IncreaseValue,
        InteractionCapability::BrowseContent => UiIntent::BeginRead,
        InteractionCapability::Activate | InteractionCapability::None => UiIntent::Activate,
    }
}

fn operation_verb(intent: UiIntent) -> &'static str {
    match intent {
        UiIntent::Select => "Selected",
        UiIntent::Expand => "Expanded",
        UiIntent::Collapse => "Collapsed",
        UiIntent::SwitchPage => "Switched to",
        UiIntent::BeginChoice => "Opened choice overlay",
        UiIntent::OpenMenu => "Opened menu",
        UiIntent::ClosePopup => "Closed popup",
        UiIntent::Toggle => "Toggled",
        UiIntent::BeginEdit
        | UiIntent::BeginExternalEdit
        | UiIntent::CommitEdit
        | UiIntent::CancelEdit => "Edited",
        UiIntent::Submit => "Submitted",
        UiIntent::SendKeyEnter => "Sent raw Enter to",
        UiIntent::IncreaseValue => "Increased",
        UiIntent::DecreaseValue => "Decreased",
        _ => "Activated",
    }
}

fn format_actuation_status(label: &str, trace: &ActuationTrace) -> String {
    let delivery = if trace.result == "success" || trace.result == "delivery-succeeded" {
        format!("{label} delivery: succeeded")
    } else {
        format!("{label} delivery: {}", trace.result)
    };
    let Some(observation) = trace.observation.as_ref() else {
        return format!("{delivery}; observed consequence: unavailable");
    };
    if observation.document_changed {
        format!("{delivery}; observed consequence: DocumentChanged")
    } else if observation.target_became_stale {
        format!("{delivery}; observed consequence: TargetBecameStale")
    } else if observation.value_changed {
        format!("{delivery}; observed consequence: ValueChanged")
    } else if observation.state_changed {
        format!("{delivery}; observed consequence: StateChanged")
    } else if observation.structure_changed {
        format!("{delivery}; observed consequence: StructureChanged")
    } else {
        format!("{delivery}; observed consequence: {:?}", observation.status)
    }
}

fn terminal_transition_outcome(evaluation: TransitionEvaluation) -> Option<TransitionOutcome> {
    match evaluation {
        TransitionEvaluation::Confirmed => Some(TransitionOutcome::Confirmed),
        TransitionEvaluation::Pending => None,
        TransitionEvaluation::Stale => Some(TransitionOutcome::Stale),
        TransitionEvaluation::ApplicationGone => Some(TransitionOutcome::ApplicationGone),
        TransitionEvaluation::Cancelled => Some(TransitionOutcome::Cancelled),
        TransitionEvaluation::Ambiguous => Some(TransitionOutcome::Ambiguous),
    }
}

fn transition_status(outcome: TransitionOutcome, label: &str, intent: UiIntent) -> String {
    match outcome {
        TransitionOutcome::Confirmed => format!("{} \"{label}\"", operation_verb(intent)),
        TransitionOutcome::Timeout => {
            format!("Action for \"{label}\" was not confirmed; current interface is shown")
        }
        TransitionOutcome::Stale => {
            format!("Control changed; choose \"{label}\" again from the current interface")
        }
        TransitionOutcome::ApplicationGone => {
            "Application changed; action outcome not confirmed".to_owned()
        }
        TransitionOutcome::Cancelled => "Action confirmation was cancelled".to_owned(),
        TransitionOutcome::Ambiguous => {
            format!("Action for \"{label}\" could not be confirmed from the current interface")
        }
        TransitionOutcome::Unverifiable => {
            format!("Action sent for \"{label}\"; its result could not be confirmed")
        }
    }
}

fn current_command_unavailable_status() -> &'static str {
    "Command is no longer available; choose from the current interface"
}

fn current_selection_unavailable_status() -> &'static str {
    "Item is no longer available; choose from the current interface"
}

fn describe_operation(intent: UiIntent, operation: &BackendOperation) -> String {
    match operation {
        BackendOperation::InvokeAction { action, .. } => action.name.clone(),
        BackendOperation::SelectCurrentItem { action, .. } => {
            debug_assert_eq!(intent, UiIntent::Select);
            action.as_ref().map_or_else(
                || "verified current selection".to_owned(),
                |action| format!("verified {}", action.name),
            )
        }
        BackendOperation::SelectCurrentTableRow { .. } => {
            debug_assert_eq!(intent, UiIntent::Select);
            "verified current Table row selection".to_owned()
        }
        BackendOperation::SwitchCurrentPage { action, .. } => {
            debug_assert_eq!(intent, UiIntent::SwitchPage);
            action.as_ref().map_or_else(
                || "verified current page selection".to_owned(),
                |action| format!("verified {}", action.name),
            )
        }
        BackendOperation::SetTextContents { .. } => "EditableText.SetTextContents".to_owned(),
        BackendOperation::SetComplexTextContents { .. } => {
            "EditableText.SetTextContents + complete Text read-back".to_owned()
        }
        BackendOperation::AdjustValue { increase, .. } => if *increase {
            "Value.increase"
        } else {
            "Value.decrease"
        }
        .to_owned(),
        BackendOperation::NativeKey { primitive, .. } => {
            format!("NativeKey::{primitive}")
        }
    }
}

fn operation_error_status(error: &BackendError) -> (String, bool) {
    match error {
        BackendError::SelectionRejected { .. } => {
            ("Selection was rejected by application".to_owned(), false)
        }
        BackendError::ObjectUnavailable(_, _) => (
            "Action failed: object became stale. Refreshing...".to_owned(),
            true,
        ),
        _ => (format!("Action failed: {error}"), false),
    }
}

fn selection_error_is_stale(error: &BackendError) -> bool {
    matches!(
        error,
        BackendError::ObjectUnavailable(_, _)
            | BackendError::SelectionTargetNotCurrent { .. }
            | BackendError::TableRowTargetNotCurrent { .. }
    )
}

fn selection_error_is_ambiguous(error: &BackendError) -> bool {
    matches!(
        error,
        BackendError::MultiSelectionUnsupported(_)
            | BackendError::SelectionReadbackAmbiguous(_)
            | BackendError::PageSwitchReadbackAmbiguous(_)
    )
}

fn selection_operation_error_status(error: &BackendError) -> (String, bool) {
    if selection_error_is_stale(error) {
        return (current_selection_unavailable_status().to_owned(), true);
    }
    if selection_error_is_ambiguous(error) {
        return (
            "Current target cannot be verified; choose from the current interface".to_owned(),
            false,
        );
    }
    match error {
        BackendError::SelectionRejected { .. } => (
            "Selection was not accepted; current interface is unchanged".to_owned(),
            false,
        ),
        BackendError::SelectionTargetUnavailable(_)
        | BackendError::SelectionUnsupported(_)
        | BackendError::PageSwitchUnsupported(_)
        | BackendError::TableRowSelectionUnsupported(_) => (
            "Current target is unavailable; choose from the current interface".to_owned(),
            false,
        ),
        _ => (
            "Current target could not be confirmed; current interface is unchanged".to_owned(),
            false,
        ),
    }
}

fn value_operation_error_status(error: &BackendError) -> (String, bool) {
    match error {
        BackendError::ObjectUnavailable(_, _) => (
            "Value operation failed: control became stale. Refreshing...".to_owned(),
            true,
        ),
        BackendError::OperationTimeout { .. } | BackendError::DbusCall { .. } => (
            "Value outcome could not be verified; refreshing authoritative GUI state".to_owned(),
            true,
        ),
        BackendError::PermissionDenied { .. } => {
            ("Application rejected the Value operation".to_owned(), false)
        }
        BackendError::ValueUnsupported(_) | BackendError::ValueUnavailable(_) => (
            "Value control is no longer safely adjustable; showing it read-only".to_owned(),
            true,
        ),
        _ => (
            "Value operation was rejected by the application".to_owned(),
            false,
        ),
    }
}

fn element_label(element: &SceneElement) -> &str {
    element.label()
}

fn preserved_status(session: &mut ExternalTextSession, reason: &str) -> String {
    session.preserve().map_or_else(
        || format!("{reason}; candidate recovery artifact could not be retained"),
        |path| {
            format!(
                "{reason}; candidate preserved privately at {}",
                path.display()
            )
        },
    )
}

fn build_scene(root: &crate::semantic::SemanticNode, mode: PresentationMode) -> TuiScene {
    match mode {
        PresentationMode::Legacy => compile_legacy_scene(root),
        PresentationMode::Transcompiled => {
            let analysis = analyze_regions(root);
            compile_scene(root, &analysis)
        }
    }
}

/// Qualify bounded complete multiline readback before advertising whole-text edit.
/// Shared by the Human runtime and the research qualification harness.
pub async fn qualify_complex_text_capabilities(
    backend: &DesktopBackend,
    cache: &mut SemanticCache,
    _content: &ContentRuntime,
) {
    qualify_complete_text_capabilities(backend, cache).await;
}

async fn qualify_complete_text_capabilities(backend: &DesktopBackend, cache: &mut SemanticCache) {
    // Reader root selection is presentation policy: another independently
    // complete text object in the same window remains editable.
    let graph = crate::semantic::RelationalSemanticGraph::new(cache);
    let scopes = InteractionScopes::analyze(cache, &graph);
    let mut candidates =
        cache
            .nodes()
            .filter(|node| {
                scopes.allows_node(node.runtime_id)
                    && !crate::transcompile::document::secret_source(cache, node.runtime_id)
            })
            .filter(|node| {
                node.text_input_kind == Some(crate::semantic::TextInputKind::Plain)
                    && node.states.contains(&SemanticState::Editable)
                    && !node.states.contains(&SemanticState::ReadOnly)
                    && node.states.iter().any(|state| {
                        matches!(state, SemanticState::Other(value) if value == "multi-line")
                    })
                    && node.debug.interfaces.iter().any(|item| item == "Text")
                    && node.debug.interfaces.iter().any(|item| item == "EditableText")
            })
            .map(|node| node.runtime_id)
            .collect::<Vec<_>>();
    candidates.sort();
    for runtime_id in candidates {
        let Some(locator) = cache
            .node(runtime_id)
            .map(|node| node.backend_locator.clone())
        else {
            continue;
        };
        if let Err(error) = backend.read_complete_multiline_text(&locator).await {
            tracing::debug!(target: "gui2tui::product", %error, "multiline qualification rejected");
            continue;
        }
        let Ok(mut node) = backend.refresh_node(&locator, false).await else {
            continue;
        };
        if !node
            .capabilities
            .contains(&SemanticCapability::EditComplexText)
        {
            node.capabilities.push(SemanticCapability::EditComplexText);
        }
        let _ = cache.refresh_node(node);
    }
}

fn surface_preview_order(
    model: &crate::content::SemanticContentModel,
    cache: &SemanticCache,
) -> (Vec<crate::content::ContentBlockId>, bool) {
    use crate::content::ContentBlockKind;
    use crate::transcompile::presentation::has_display_text;
    let order = model.reading_order();
    let readable = |block: &crate::content::ContentBlock| {
        block.text.visible_text().is_some_and(has_display_text)
            || block.label.as_deref().is_some_and(has_display_text)
            || cache.node(block.source).is_some_and(|node| {
                node.text_input_kind != Some(crate::semantic::TextInputKind::Password)
                    && node.value.as_deref().is_some_and(has_display_text)
            })
    };
    let mut narrative = std::collections::HashSet::new();
    let mut pending = model
        .blocks
        .iter()
        .filter(|block| {
            matches!(
                block.kind,
                ContentBlockKind::Paragraph | ContentBlockKind::Quote
            ) && readable(block)
        })
        .map(|block| block.id)
        .collect::<Vec<_>>();
    while let Some(id) = pending.pop() {
        if narrative.insert(id)
            && let Some(block) = model.block(id)
        {
            pending.extend(block.children.iter().copied());
        }
    }
    // This is a bounded Surface excerpt, never a replacement reading order.
    // Keep paragraph-owned links/references; the full model and Reader do not change.
    let preview = if narrative.is_empty() {
        let start = order
            .iter()
            .position(|id| {
                model.block(*id).is_some_and(|block| {
                    matches!(block.kind, ContentBlockKind::Heading { .. }) && readable(block)
                })
            })
            .unwrap_or(0);
        order[start..].to_vec()
    } else {
        order
            .iter()
            .copied()
            .filter(|id| {
                model.block(*id).is_some_and(|block| {
                    narrative.contains(id)
                        || matches!(
                            block.kind,
                            ContentBlockKind::Heading { .. } | ContentBlockKind::TableAnchor
                        )
                })
            })
            .collect()
    };
    let excerpt = preview.len() < order.len();
    (preview, excerpt)
}

fn default_active_region(layout: &LayoutAnalysis) -> Option<SpatialRegionId> {
    layout
        .plan
        .regions
        .iter()
        .find(|region| region.kind == crate::transcompile::SpatialRegionKind::PrimaryContent)
        .or_else(|| {
            layout
                .plan
                .regions
                .iter()
                .filter(|region| {
                    region.obligation == crate::transcompile::PresentationObligation::Persistent
                        && region.demand != crate::transcompile::LayoutDemand::Hidden
                })
                .max_by_key(|region| default_surface_rank(region))
        })
        .or_else(|| {
            layout
                .plan
                .regions
                .iter()
                .filter(|region| {
                    region.demand != crate::transcompile::LayoutDemand::Hidden
                        && region.presentation.meaningful_items > 0
                })
                .max_by_key(|region| default_surface_rank(region))
        })
        .map(|region| region.id)
}

fn default_surface_rank(region: &SpatialRegion) -> (u8, u8, bool, usize) {
    let task = default_surface_task_rank(region.presentation.kind);
    let demand = match region.demand {
        crate::transcompile::LayoutDemand::Expand => 5,
        crate::transcompile::LayoutDemand::Supporting => 4,
        crate::transcompile::LayoutDemand::Compact => 3,
        crate::transcompile::LayoutDemand::Minimal => 2,
        crate::transcompile::LayoutDemand::Hidden => 0,
    };
    (
        task,
        demand,
        region.bounds.is_some(),
        region.presentation.meaningful_items.min(8),
    )
}

fn default_surface_task_rank(kind: RegionPresentationKind) -> u8 {
    match kind {
        RegionPresentationKind::InlineContent => 6,
        RegionPresentationKind::GraphicalPlaceholder => 5,
        RegionPresentationKind::Form
        | RegionPresentationKind::Table
        | RegionPresentationKind::WorkspacePane => 4,
        RegionPresentationKind::InputSurface
        | RegionPresentationKind::Navigation
        | RegionPresentationKind::ChoiceList => 3,
        RegionPresentationKind::ControlGroup => 2,
        RegionPresentationKind::CommandBar
        | RegionPresentationKind::Status
        | RegionPresentationKind::CollapsedSummary => 1,
        RegionPresentationKind::Structural
        | RegionPresentationKind::DiagnosticOnly
        | RegionPresentationKind::Empty => 0,
    }
}

async fn build_spatial_layout(
    backend: &DesktopBackend,
    cache: &crate::semantic::SemanticCache,
    content: &ContentRuntime,
    generation: Option<crate::runtime::ApplicationGenerationId>,
    document: &crate::transcompile::document::TuiDocument,
) -> Option<(LayoutAnalysis, SpatialEvidenceIndex)> {
    let generation = generation?;
    let tree = cache.materialize_tree().ok()?;
    let analysis = document.human_regions(cache);
    let budget = SpatialProbeBudget::default();
    let evidence = if let Some(atspi) = backend.as_atspi() {
        SpatialEvidenceIndex::from_backend(&tree, generation, budget, atspi).await
    } else {
        SpatialEvidenceIndex::from_tree(&tree, generation, budget)
    };
    let presentation = RegionPresentationContext::from_content_runtime(content);
    let layout = infer_layout_with_presentations(&analysis, &tree, &evidence, Some(&presentation));
    Some((layout, evidence))
}

pub(super) async fn enrich_choice_selections(
    backend: &DesktopBackend,
    cache: &mut SemanticCache,
    cancel: Option<&crate::modality::CancellationToken>,
) {
    let scopes =
        InteractionScopes::analyze(cache, &crate::semantic::RelationalSemanticGraph::new(cache));
    let mut owners: Vec<_> = cache
        .nodes()
        .filter(|n| {
            scopes.allows_node(n.runtime_id)
                && !crate::transcompile::document::secret_source(cache, n.runtime_id)
                && matches!(n.role, SemanticRole::ComboBox | SemanticRole::List)
                && n.debug.interfaces.iter().any(|i| i == "Selection")
        })
        .map(|n| (n.runtime_id, n.backend_locator.clone()))
        .collect();
    owners.sort_by_key(|(id, _)| *id);
    for (id, locator) in owners {
        if cancel.is_some_and(|token| token.is_cancelled()) {
            break;
        }
        let read = match backend.read_public_selection(&locator, cancel).await {
            Ok(members) => crate::semantic::SelectionRead::Known(members),
            Err(_) => crate::semantic::SelectionRead::Unavailable,
        };
        cache.set_selection_read(id, read);
    }
}

async fn enrich_relational_cache(
    backend: &DesktopBackend,
    cache: &mut SemanticCache,
    mode: PresentationMode,
) -> Result<(), BackendError> {
    let tree = cache
        .materialize_tree()
        .map_err(|error| BackendError::SemanticCache(error.to_string()))?;
    let preliminary = build_scene(&tree, mode);
    let provisional_graph = crate::semantic::RelationalSemanticGraph::new(cache);
    let provisional_scopes = InteractionScopes::analyze(cache, &provisional_graph);
    let focused = cache
        .nodes()
        .find(|node| node.states.contains(&SemanticState::Focused))
        .map(|node| node.runtime_id);
    let active_scope: std::collections::HashSet<_> = cache
        .nodes()
        .filter(|node| {
            provisional_scopes.scope_for_node(node.runtime_id) == Some(provisional_scopes.active())
        })
        .map(|node| node.runtime_id)
        .collect();
    let visible_scene = preliminary
        .elements
        .iter()
        .flat_map(|element| element.sources.iter().copied())
        .collect();
    let window_root = provisional_scopes
        .scope(provisional_scopes.active())
        .map(|scope| scope.root)
        .and_then(|mut id| {
            loop {
                let node = cache.node(id)?;
                if matches!(node.role, SemanticRole::Window | SemanticRole::Dialog) {
                    break Some(id);
                }
                id = node.parent?;
            }
        });
    let mut current_window = std::collections::HashSet::new();
    if let Some(root) = window_root {
        collect_cached_subtree_ids(cache, root, &mut current_window);
    }
    let budget = if cache.node_count() <= 512 {
        cache.node_count()
    } else {
        LARGE_TREE_RELATION_CANDIDATE_LIMIT
    };
    let schedule = schedule_relation_candidates(
        cache,
        &RelationPriorityContext {
            focused,
            active_scope,
            visible_scene,
            current_window,
        },
        budget,
    );
    let candidates: Vec<_> = schedule
        .candidates
        .iter()
        .map(|candidate| candidate.runtime_id)
        .collect();
    let metrics = backend.enrich_relations(cache, &candidates).await;
    tracing::debug!(
        budget = schedule.budget,
        deferred = schedule.deferred,
        focused =
            schedule
                .candidates
                .iter()
                .filter(|candidate| candidate.reason
                    == crate::semantic::RelationPriorityReason::Focused)
                .count(),
        active_scope = schedule
            .candidates
            .iter()
            .filter(|candidate| candidate.reason
                == crate::semantic::RelationPriorityReason::ActiveScope)
            .count(),
        visible_scene = schedule
            .candidates
            .iter()
            .filter(|candidate| candidate.reason
                == crate::semantic::RelationPriorityReason::VisibleScene)
            .count(),
        relation_sensitive = schedule
            .candidates
            .iter()
            .filter(|candidate| candidate.reason
                == crate::semantic::RelationPriorityReason::RelationSensitiveRole)
            .count(),
        current_window = schedule
            .candidates
            .iter()
            .filter(|candidate| candidate.reason
                == crate::semantic::RelationPriorityReason::CurrentWindow)
            .count(),
        background = schedule
            .candidates
            .iter()
            .filter(
                |candidate| candidate.reason == crate::semantic::RelationPriorityReason::Background
            )
            .count(),
        candidates = metrics.candidate_nodes,
        relation_rpcs = metrics.rpc_count,
        relations = metrics.relations_found,
        unresolved = metrics.unresolved_targets,
        unavailable = metrics.unavailable_nodes,
        relation_ms = metrics.duration.as_secs_f64() * 1000.0,
        "priority-driven semantic relation enrichment"
    );
    enrich_choice_selections(backend, cache, None).await;
    Ok(())
}

fn collect_cached_subtree_ids(
    cache: &SemanticCache,
    root: RuntimeNodeId,
    output: &mut std::collections::HashSet<RuntimeNodeId>,
) {
    if !output.insert(root) {
        return;
    }
    if let Some(node) = cache.node(root) {
        for child in &node.children {
            collect_cached_subtree_ids(cache, *child, output);
        }
    }
}

fn document_identity(
    runtime: &crate::runtime::RuntimeSession,
    observation_id: u64,
) -> crate::transcompile::document::DocumentObservation {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    crate::transcompile::document::DocumentObservation {
        session: runtime.id.clone(),
        generation: runtime.generation().expect("live runtime generation"),
        observation_id,
        started_at_ms: now,
        finished_at_ms: now,
    }
}

/// Human formatting over shared public facts. No scene-derived label source.
pub(super) fn public_action_entries_for_document(
    document: &crate::transcompile::document::TuiDocument,
) -> Vec<(
    RuntimeNodeId,
    BackendLocator,
    String,
    super::palette::PublicOperation,
)> {
    use crate::tui::palette::PublicOperation;
    let mut actions = Vec::new();
    for node in document.nodes.values() {
        if !crate::tui::action::is_public_action_target(&node.states) {
            continue;
        }
        let mut ancestry = Vec::new();
        let mut parent = node.parent;
        for _ in 0..8 {
            let Some(owner) = parent.and_then(|id| document.nodes.get(&id)) else {
                break;
            };
            if let Some(name) = owner.name.as_deref().filter(|name| !name.trim().is_empty()) {
                ancestry.push(name.to_owned());
            }
            parent = owner.parent;
            if ancestry.len() == 2 {
                break;
            }
        }
        ancestry.reverse();
        let Some(shared_label) = document.operation_label(node.runtime_id) else {
            continue;
        };
        let display_name = match shared_label.origin {
            crate::transcompile::document::OperationLabelOrigin::RoleFallback => {
                shared_label.display_label
            }
            _ => format!("{} [{}]", shared_label.display_label, node.role),
        };
        let mut label = format!(
            "{} #{}{}",
            display_name,
            node.runtime_id,
            if ancestry.is_empty() {
                String::new()
            } else {
                format!(" · {}", ancestry.join(" / "))
            },
        );
        if crate::semantic::showing_state_readback(
            &node.states,
            &node.truncations,
            &node.debug.interfaces,
        )
        .1 == Some(false)
        {
            label.push_str(" · Showing=false");
        }
        if let Some(value) = document.control_value_hint(node.runtime_id) {
            label.push_str(&format!(" · {value}"));
        }
        if let Some(hint) =
            crate::transcompile::document::annotations::human_hint(document, node.runtime_id)
        {
            label.push_str(" · ");
            label.push_str(&hint);
        }
        for descriptor in document
            .operations
            .iter()
            .filter(|op| op.target == node.runtime_id)
        {
            let operation = descriptor.operation.clone();
            let suffix = match &operation {
                PublicOperation::EditRange => "Edit range (insert/delete/replace)".to_owned(),
                PublicOperation::ReadSelection => "Read text selection".to_owned(),
                PublicOperation::EditText { multiline } => if *multiline {
                    "Edit whole text"
                } else {
                    "Edit text"
                }
                .to_owned(),
                PublicOperation::Action(name) => document
                    .action_presentation(node.runtime_id, &operation)
                    .map(|presentation| presentation.display_label)
                    .unwrap_or_else(|| format!("Action: {name}")),
                PublicOperation::Selection { selected, .. } => format!(
                    "{} selection",
                    if *selected { "Add to" } else { "Remove from" }
                ),
                PublicOperation::SetValue => "Set value".to_owned(),
                PublicOperation::Value { increase } => {
                    format!("Value {}", if *increase { "increase" } else { "decrease" })
                }
            };
            actions.push((
                node.runtime_id,
                node.backend_locator.clone(),
                format!("{label} › {suffix}"),
                operation,
            ));
        }
    }
    actions
}

async fn collect_table_positions(
    backend: &DesktopBackend,
    cache: &SemanticCache,
    cancel: &crate::modality::CancellationToken,
) -> Result<
    std::collections::BTreeMap<RuntimeNodeId, crate::content::TablePositionRead>,
    BackendError,
> {
    let scopes =
        InteractionScopes::analyze(cache, &crate::semantic::RelationalSemanticGraph::new(cache));
    let mut cells: Vec<_> = cache
        .nodes()
        .filter(|n| {
            n.role == SemanticRole::Cell
                && scopes.allows_node(n.runtime_id)
                && !crate::transcompile::document::secret_source(cache, n.runtime_id)
                && n.debug.interfaces.iter().any(|i| i == "TableCell")
        })
        .collect();
    cells.sort_by_key(|n| n.runtime_id);
    let mut positions = std::collections::BTreeMap::new();
    for cell in cells {
        if cancel.is_cancelled() {
            return Err(BackendError::SemanticCache(
                "Table position collection cancelled".into(),
            ));
        }
        let mut parent = cell.parent;
        let owner = loop {
            let Some(node) = parent.and_then(|id| cache.node(id)) else {
                break None;
            };
            if node.role == SemanticRole::Table {
                break Some(node);
            }
            parent = node.parent;
        };
        let Some(owner) = owner.filter(|n| {
            scopes.allows_node(n.runtime_id)
                && !crate::transcompile::document::secret_source(cache, n.runtime_id)
        }) else {
            continue;
        };
        let read = match backend
            .current_table_cell_structure(&owner.backend_locator, &cell.backend_locator)
            .await
        {
            Ok((row, column, row_span, column_span)) => crate::content::TablePositionRead::Known {
                row,
                column,
                row_span,
                column_span,
            },
            Err(_) => crate::content::TablePositionRead::Unavailable,
        };
        positions.insert(cell.runtime_id, read);
    }
    if cancel.is_cancelled() {
        return Err(BackendError::SemanticCache(
            "Table position collection cancelled".into(),
        ));
    }
    Ok(positions)
}

async fn collect_value_domains(
    backend: &DesktopBackend,
    cache: &SemanticCache,
    scopes: &InteractionScopes,
    cancel: &crate::modality::CancellationToken,
    editable_only: bool,
) -> Result<
    std::collections::BTreeMap<RuntimeNodeId, crate::transcompile::document::ValueDomain>,
    BackendError,
> {
    use crate::transcompile::document::{self, ValueDomain};
    use std::collections::BTreeMap;
    let mut values = BTreeMap::new();
    let mut value_sources: Vec<_> = cache
        .nodes()
        .filter(|n| {
            scopes.allows_node(n.runtime_id)
                && (!editable_only || n.debug.interfaces.iter().any(|i| i == "EditableText"))
                && !document::secret_source(cache, n.runtime_id)
                && n.debug.interfaces.iter().any(|i| i == "Value")
        })
        .map(|n| (n.runtime_id, n.backend_locator.clone()))
        .collect();
    value_sources.sort_by_key(|(id, _)| *id);
    for (id, locator) in value_sources {
        if cancel.is_cancelled() {
            return Err(BackendError::SemanticCache(
                "Value observation cancelled".into(),
            ));
        }
        let domain = match backend.read_public_value_domain(&locator).await {
            Ok((current, min, max, step))
                if [current, min, max, step].iter().all(|v| v.is_finite()) =>
            {
                ValueDomain::Known {
                    current,
                    min,
                    max,
                    step,
                }
            }
            _ => ValueDomain::Unavailable,
        };
        values.insert(id, domain);
    }
    Ok(values)
}

async fn organize_live_document(
    backend: &DesktopBackend,
    cache: &SemanticCache,
    observation: crate::transcompile::document::DocumentObservation,
    table_positions: &std::collections::BTreeMap<RuntimeNodeId, crate::content::TablePositionRead>,
    cancel: &crate::modality::CancellationToken,
) -> Result<
    (
        crate::transcompile::document::TuiDocument,
        InteractionScopes,
    ),
    BackendError,
> {
    let scopes =
        InteractionScopes::analyze(cache, &crate::semantic::RelationalSemanticGraph::new(cache));
    let values = collect_value_domains(backend, cache, &scopes, cancel, true).await?;
    organize_current_document(cache, observation, table_positions, &values, scopes)
}

fn organize_current_document(
    cache: &SemanticCache,
    observation: crate::transcompile::document::DocumentObservation,
    table_positions: &std::collections::BTreeMap<RuntimeNodeId, crate::content::TablePositionRead>,
    values: &std::collections::BTreeMap<RuntimeNodeId, crate::transcompile::document::ValueDomain>,
    scopes: InteractionScopes,
) -> Result<
    (
        crate::transcompile::document::TuiDocument,
        InteractionScopes,
    ),
    BackendError,
> {
    use crate::transcompile::document::{DocumentInput, build_document, public_operations};
    let operations = public_operations(cache, &scopes, values);
    let roots = crate::content::ContentCatalog::document_roots(cache);
    let document = build_document(&DocumentInput {
        observation,
        cache,
        scopes: &scopes,
        redacted: &Default::default(),
        text_reads: &Default::default(),
        value_domains: values,
        metadata_reads: &Default::default(),
        table_positions,
        content_roots: &roots,
        operations: &operations,
    })
    .map_err(|e| BackendError::SemanticCache(e.to_string()))?;
    Ok((document, scopes))
}

#[cfg(test)]
fn build_contextual_view(
    cache: &SemanticCache,
    mode: PresentationMode,
    content: &crate::content::ContentCatalog,
) -> Result<(TuiScene, InteractionScopes, CommandHierarchy, ChoiceCatalog), BackendError> {
    let mut runtime = crate::runtime::RuntimeSession::default();
    runtime.open_application(cache.node(cache.root_id()).unwrap().backend_locator.clone());
    let (document, scopes) = organize_current_document(
        cache,
        document_identity(&runtime, 1),
        &Default::default(),
        &Default::default(),
        InteractionScopes::analyze(cache, &crate::semantic::RelationalSemanticGraph::new(cache)),
    )?;
    build_document_view(cache, mode, content, &document, &scopes)
}

fn build_document_view(
    cache: &SemanticCache,
    mode: PresentationMode,
    content: &crate::content::ContentCatalog,
    document: &crate::transcompile::document::TuiDocument,
    scopes: &InteractionScopes,
) -> Result<(TuiScene, InteractionScopes, CommandHierarchy, ChoiceCatalog), BackendError> {
    let human_started = Instant::now();
    let tree = document.semantic_tree();
    let scopes = scopes.clone();
    let choices = document.choices.clone();
    let mut scene = match mode {
        PresentationMode::Legacy => compile_legacy_scene(&tree),
        PresentationMode::Transcompiled => compile_scene(&tree, &document.human_regions(cache)),
    };
    let mut promoted_choice_options = std::collections::HashSet::new();
    for choice in choices.choices() {
        let Some(owner) = cache.node(choice.owner) else {
            continue;
        };
        // A list can organize independent actions without selecting a member.
        if owner.role == SemanticRole::List && !choice.is_interactive() {
            continue;
        }
        let option_ids: std::collections::HashSet<_> = choice
            .options
            .options()
            .iter()
            .map(|option| option.runtime_id)
            .collect();
        let candidate = scene.elements.iter().position(|element| {
            element
                .binding
                .as_ref()
                .is_some_and(|binding| binding.runtime_id == choice.owner)
                || (matches!(element.kind, SceneElementKind::Group { .. })
                    && (element.sources.contains(&choice.owner)
                        || (!option_ids.is_empty()
                            && option_ids.iter().all(|id| element.sources.contains(id)))))
        });
        let Some(index) = candidate else { continue };
        // An editable ComboBox is a text-entry surface (for example a
        // browser location/search bar), not a choice-only selector. Keep its
        // Field binding so generic EditText remains available even when the
        // provider also exposes Selection/has-popup metadata.
        if (owner.text_input_kind == Some(crate::semantic::TextInputKind::Plain)
            && owner.capabilities.contains(&SemanticCapability::EditText))
            || scene.elements[index]
                .binding
                .as_ref()
                .is_some_and(|binding| {
                    binding.capability == InteractionCapability::EditText
                        && element_sources_include_descendant(
                            cache,
                            &scene.elements[index].sources,
                            owner.runtime_id,
                            binding.runtime_id,
                        )
                })
        {
            continue;
        }
        let existing_label = match &scene.elements[index].kind {
            SceneElementKind::Group { label } | SceneElementKind::Selector { label } => {
                Some(label.clone())
            }
            _ => None,
        };
        let owner_label = existing_label
            .or_else(|| owner.name.clone())
            .unwrap_or_else(|| "Choice".to_owned());
        let label = choice_scene_label(choice, &owner_label);
        scene.elements[index].kind = SceneElementKind::Selector { label };
        scene.elements[index].binding = Some(SceneBinding {
            runtime_id: choice.owner,
            backend_locator: owner.backend_locator.clone(),
            semantic_role: owner.role.clone(),
            actions: owner.actions.clone(),
            capability: if choice.is_interactive() {
                InteractionCapability::Choose
            } else {
                InteractionCapability::None
            },
            default_intent: UiIntent::BeginChoice,
        });
        promoted_choice_options.extend(option_ids);
    }
    scene.elements.retain(|element| {
        element.binding.as_ref().is_none_or(|binding| {
            binding.capability == InteractionCapability::Choose
                || !promoted_choice_options.contains(&binding.runtime_id)
        })
    });
    // Choice discovery may consume a ComboBox's presentation even when the
    // same node also exposes the stronger plain-text editing capability.
    // Restore that authoritative edit binding before scope filtering so an
    // editable field cannot become an unbound decorative selector.
    for element in &mut scene.elements {
        if element.binding.is_some() || !matches!(element.kind, SceneElementKind::Field { .. }) {
            continue;
        }
        let Some(node) = element
            .sources
            .iter()
            .find_map(|source| cache.node(*source))
        else {
            continue;
        };
        if node.text_input_kind != Some(crate::semantic::TextInputKind::Plain)
            || !node.capabilities.contains(&SemanticCapability::EditText)
        {
            continue;
        }
        element.binding = Some(SceneBinding {
            runtime_id: node.runtime_id,
            backend_locator: node.backend_locator.clone(),
            semantic_role: node.role.clone(),
            actions: node.actions.clone(),
            capability: InteractionCapability::EditText,
            default_intent: UiIntent::BeginEdit,
        });
    }
    let commands = document.commands.clone();
    for element in &mut scene.elements {
        if let Some(binding) = &element.binding
            && (!scopes.allows_node(binding.runtime_id)
                || (matches!(
                    binding.capability,
                    InteractionCapability::Activate
                        | InteractionCapability::Toggle
                        | InteractionCapability::Select
                        | InteractionCapability::Expand
                        | InteractionCapability::Collapse
                        | InteractionCapability::SwitchPage
                        | InteractionCapability::OpenMenu
                ) && !commands.validates_current_target(
                    binding.runtime_id,
                    &binding.backend_locator,
                    scopes
                        .scope_for_node(binding.runtime_id)
                        .unwrap_or(scopes.active()),
                    binding.default_intent,
                )))
        {
            element.binding = None;
        }
    }
    compress_content_scene(&mut scene, cache, content);
    for element in &mut scene.elements {
        let Some(binding) = &element.binding else {
            continue;
        };
        if crate::transcompile::document::secret_source(cache, binding.runtime_id) {
            continue;
        }
        match &mut element.kind {
            SceneElementKind::Field { label, display, .. }
            | SceneElementKind::Value { label, display } => {
                if let Some(shared) = document.operation_label(binding.runtime_id)
                    && (shared.origin
                        == crate::transcompile::document::OperationLabelOrigin::InputOwner
                        || document
                            .nodes
                            .get(&binding.runtime_id)
                            .is_some_and(|n| n.role == SemanticRole::TextInput))
                {
                    *label = shared.display_label;
                }
                if let Some(crate::transcompile::document::ValueDomain::Known { current, .. }) =
                    document.value_domains.get(&binding.runtime_id)
                    && let Some(text) = cache
                        .node(binding.runtime_id)
                        .and_then(|n| n.value.as_deref())
                    && text.trim().parse::<f64>().ok() != Some(*current)
                {
                    *display = format!("text={text} · AX value={current}");
                }
            }
            _ => {}
        }
    }
    tracing::debug!(
        target: "gui2tui::product",
        human_scene_ms = human_started.elapsed().as_secs_f64() * 1000.0,
        "Human scene projection from shared document"
    );
    Ok((scene, scopes, commands, choices))
}

fn apply_human_capability_projection(
    scene: &mut TuiScene,
    commands: &mut CommandHierarchy,
    graph: &mut CapabilityGraph,
) {
    for element in &mut scene.elements {
        // Content summaries are bound by the public content model. Browsing
        // them is local reader navigation, not a backend table capability.
        if matches!(element.kind, SceneElementKind::DocumentSummary { .. }) {
            continue;
        }
        let Some(binding) = element.binding.as_mut() else {
            continue;
        };
        let capability = match binding.capability {
            InteractionCapability::None => continue,
            InteractionCapability::Activate => HumanCapability::Activate,
            InteractionCapability::Toggle => HumanCapability::Toggle,
            InteractionCapability::Select => HumanCapability::Select,
            InteractionCapability::Expand => HumanCapability::Expand,
            InteractionCapability::Collapse => HumanCapability::Collapse,
            InteractionCapability::SwitchPage => HumanCapability::SwitchPage,
            InteractionCapability::Choose => HumanCapability::Choose,
            InteractionCapability::OpenMenu => HumanCapability::OpenMenu,
            InteractionCapability::EditText => HumanCapability::EditText,
            InteractionCapability::AdjustValue => HumanCapability::AdjustValue,
            InteractionCapability::BrowseContent => HumanCapability::BrowseContent,
        };
        // The graph records the semantic projection; it must not veto a
        // binding already resolved by the authoritative scene pipeline.
        graph.register_human_capability(binding.runtime_id, capability);
    }
    commands.retain_commands(|command| {
        let capability = match command.intent {
            UiIntent::Activate => HumanCapability::Activate,
            UiIntent::Toggle => HumanCapability::Toggle,
            UiIntent::Select => HumanCapability::Select,
            UiIntent::Expand => HumanCapability::Expand,
            UiIntent::Collapse => HumanCapability::Collapse,
            UiIntent::SwitchPage => HumanCapability::SwitchPage,
            UiIntent::OpenMenu => HumanCapability::OpenMenu,
            _ => return true,
        };
        graph.register_human_capability(command.source, capability);
        true
    });
}

fn element_sources_include_descendant(
    cache: &SemanticCache,
    sources: &[RuntimeNodeId],
    ancestor: RuntimeNodeId,
    descendant: RuntimeNodeId,
) -> bool {
    if !sources.contains(&ancestor) || !sources.contains(&descendant) {
        return false;
    }
    let mut current = Some(descendant);
    while let Some(runtime_id) = current {
        if runtime_id == ancestor {
            return true;
        }
        current = cache.node(runtime_id).and_then(|node| node.parent);
    }
    false
}

fn choice_scene_label(choice: &crate::transcompile::SemanticChoice, owner_label: &str) -> String {
    let current = choice.current.and_then(|id| {
        choice
            .options
            .options()
            .iter()
            .find(|option| option.runtime_id == id)
            .map(|option| option.label.clone())
    });
    match (&choice.options, current) {
        (ChoiceOptions::Unavailable, _) => format!("{owner_label} (options unavailable)"),
        (_, Some(value))
            if choice
                .options
                .options()
                .iter()
                .any(|option| option.label == owner_label)
                || owner_label.ends_with(&format!(": {value}")) =>
        {
            format!("Choice: {value}")
        }
        (_, Some(value)) => format!("{owner_label}: {value}"),
        _ => format!(
            "{owner_label} ({})",
            match choice.current_source {
                "no_selected_member" => "no selection",
                "multiple_selected_members" => "multiple selections",
                "selection_read_failed" => "selection read failed",
                "unresolved_public_selection" => "selected item not in available options",
                _ => "current value not reported",
            }
        ),
    }
}

#[cfg(test)]
mod tests {
    use crate::semantic::{
        BackendLocator, CollectionCompleteness, RuntimeNodeId, SemanticAction, SemanticNode,
        SemanticRole,
    };
    use crate::transcompile::{
        ChoiceOption, ChoiceOptions, DisclosureRequirement, DismissBehavior, PresentationStrategy,
        SceneBinding, SemanticChoice,
    };

    use super::*;

    fn element(
        semantic_role: SemanticRole,
        kind: SceneElementKind,
        capability: InteractionCapability,
    ) -> SceneElement {
        let default_intent = match capability {
            InteractionCapability::Toggle => UiIntent::Toggle,
            InteractionCapability::Select => UiIntent::Select,
            InteractionCapability::Expand => UiIntent::Expand,
            InteractionCapability::Collapse => UiIntent::Collapse,
            InteractionCapability::SwitchPage => UiIntent::SwitchPage,
            InteractionCapability::Choose => UiIntent::BeginChoice,
            InteractionCapability::OpenMenu => UiIntent::OpenMenu,
            InteractionCapability::EditText => UiIntent::BeginEdit,
            _ => UiIntent::Activate,
        };
        SceneElement {
            id: SceneElementId::new(1),
            kind,
            sources: vec![RuntimeNodeId::new(1)],
            binding: Some(SceneBinding {
                runtime_id: RuntimeNodeId::new(1),
                backend_locator: BackendLocator::new(":1.2", "/node"),
                semantic_role,
                actions: vec![SemanticAction {
                    index: 0,
                    name: "Click".to_owned(),
                    description: None,
                    keybinding: None,
                }],
                capability,
                default_intent,
            }),
            strategy: PresentationStrategy::DirectWidget,
        }
    }

    #[test]
    fn public_action_labels_use_shared_document_sources_and_hide_boundary_payload() {
        fn node(
            id: u64,
            role: SemanticRole,
            name: Option<&str>,
            children: Vec<SemanticNode>,
        ) -> SemanticNode {
            SemanticNode {
                runtime_id: RuntimeNodeId::new(id),
                backend_locator: BackendLocator::new(":1.80", format!("/n/{id}")),
                index_in_parent: None,
                role,
                name: name.map(str::to_owned),
                description: None,
                value: None,
                text_input_kind: None,
                states: vec![SemanticState::Enabled],
                actions: Vec::new(),
                capabilities: Vec::new(),
                children,
                truncations: Vec::new(),
                debug: Default::default(),
            }
        }
        let mut named = node(3, SemanticRole::Button, Some("Public name"), Vec::new());
        named.actions.push(SemanticAction {
            index: 4,
            name: "press".into(),
            description: None,
            keybinding: None,
        });
        let mut unnamed = node(4, SemanticRole::Button, None, Vec::new());
        unnamed.actions = named.actions.clone();
        let mut dialog = node(
            2,
            SemanticRole::Dialog,
            Some("Current dialog"),
            vec![named, unnamed],
        );
        dialog.states.extend([
            SemanticState::Other("showing".into()),
            SemanticState::Other("modal".into()),
        ]);
        let cache = SemanticCache::from_snapshot(node(
            1,
            SemanticRole::Window,
            Some("OUTSIDE_BOUNDARY_LABEL"),
            vec![dialog],
        ))
        .unwrap();
        let mut runtime = crate::runtime::RuntimeSession::default();
        runtime.open_application(cache.node(cache.root_id()).unwrap().backend_locator.clone());
        let (document, _) = organize_current_document(
            &cache,
            document_identity(&runtime, 1),
            &Default::default(),
            &Default::default(),
            InteractionScopes::analyze(
                &cache,
                &crate::semantic::RelationalSemanticGraph::new(&cache),
            ),
        )
        .unwrap();
        let actions = public_action_entries_for_document(&document);
        assert_eq!(actions.len(), document.operations.len());
        assert!(!actions.is_empty());
        assert!(!format!("{actions:?}").contains("OUTSIDE_BOUNDARY_LABEL"));
        let wire = crate::transcompile::document::wire::to_public_document(&document);
        for operation in &document.operations {
            let label = document.operation_label(operation.target).unwrap();
            let human = actions
                .iter()
                .find(|(target, _, _, op)| {
                    *target == operation.target && *op == operation.operation
                })
                .unwrap();
            let expected_target = if label.origin
                == crate::transcompile::document::OperationLabelOrigin::RoleFallback
            {
                format!("{} #{}", label.display_label, operation.target)
            } else {
                format!(
                    "{} [{}] #{}",
                    label.display_label, document.nodes[&operation.target].role, operation.target
                )
            };
            assert!(human.2.starts_with(&expected_target));
            let agent = wire["operations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|op| op["id"] == operation.id)
                .unwrap();
            assert_eq!(agent["label"], label.display_label);
            assert!(
                label
                    .source_nodes
                    .iter()
                    .all(|id| document.nodes.contains_key(id))
            );
        }
        assert!(
            document
                .operation_label(
                    document
                        .nodes
                        .keys()
                        .find(|id| document.boundary_nodes.contains(id))
                        .copied()
                        .unwrap()
                )
                .is_none()
        );
    }

    #[test]
    fn capability_projection_preserves_document_reader_binding() {
        let root = SemanticNode {
            runtime_id: RuntimeNodeId::new(1),
            backend_locator: BackendLocator::new(":1.2", "/document"),
            index_in_parent: None,
            role: SemanticRole::Document,
            name: Some("Article".to_owned()),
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
        let cache = SemanticCache::from_snapshot(root).unwrap();
        let content = crate::content::ContentCatalog::analyze(&cache);
        let (mut scene, scopes, mut commands, _) =
            build_contextual_view(&cache, PresentationMode::Transcompiled, &content).unwrap();
        let mut runtime = crate::runtime::RuntimeSession::default();
        let generation = runtime.open_application(BackendLocator::new(":1.2", "/document"));
        let mut graph = CapabilityGraph::new(runtime.id.clone(), generation, &cache, &scopes);
        // The graph is an observer, not a second authority over scene bindings.
        let mut already_resolved = element(
            SemanticRole::TextInput,
            SceneElementKind::Field {
                label: "Resolved input".into(),
                display: String::new(),
                input_kind: crate::semantic::TextInputKind::Plain,
            },
            InteractionCapability::EditText,
        );
        already_resolved.id = SceneElementId::new(999);
        scene.elements.push(already_resolved);
        apply_human_capability_projection(&mut scene, &mut commands, &mut graph);
        assert!(scene.elements.last().unwrap().binding.is_some());
        let summary = scene
            .elements
            .iter()
            .find(|element| matches!(element.kind, SceneElementKind::DocumentSummary { .. }))
            .expect("public content summary");
        assert_eq!(
            summary.binding.as_ref().unwrap().capability,
            InteractionCapability::BrowseContent
        );
    }

    #[test]
    fn surface_excerpt_preserves_reader_order_and_paragraph_owned_links() {
        let make = |id, role, name: &str| SemanticNode {
            runtime_id: RuntimeNodeId::new(id),
            backend_locator: BackendLocator::new(":1.2", format!("/node/{id}")),
            index_in_parent: None,
            role,
            name: Some(name.into()),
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
        let mut root = make(1, SemanticRole::Document, "Document");
        let navigation = make(2, SemanticRole::Link, "Navigation destination");
        let heading = make(3, SemanticRole::Heading, "Topic");
        let mut paragraph = make(
            4,
            SemanticRole::Paragraph,
            "Body with an embedded reference",
        );
        paragraph
            .children
            .push(make(5, SemanticRole::Link, "Related reference"));
        root.children = vec![navigation, heading, paragraph];
        let cache = SemanticCache::from_snapshot(root).unwrap();
        let catalog = crate::content::ContentCatalog::analyze(&cache);
        let model = catalog.get(cache.root_id()).unwrap();
        let runtime_id = |id| {
            cache
                .runtime_id(&BackendLocator::new(":1.2", format!("/node/{id}")))
                .unwrap()
        };
        let original = model.reading_order();
        let (preview, excerpt) = surface_preview_order(model, &cache);
        let sources = preview
            .iter()
            .map(|id| model.block(*id).unwrap().source)
            .collect::<Vec<_>>();
        assert!(excerpt);
        assert_eq!(sources, vec![runtime_id(3), runtime_id(4), runtime_id(5)]);
        assert_eq!(model.reading_order(), original);
        assert!(
            original
                .iter()
                .any(|id| model.block(*id).unwrap().source == runtime_id(2))
        );
    }

    #[test]
    fn default_region_selection_prioritizes_task_surface_over_control_density() {
        assert!(
            default_surface_task_rank(RegionPresentationKind::GraphicalPlaceholder)
                > default_surface_task_rank(RegionPresentationKind::ControlGroup)
        );
        assert!(
            default_surface_task_rank(RegionPresentationKind::Form)
                > default_surface_task_rank(RegionPresentationKind::CommandBar)
        );
    }

    #[test]
    fn navigation_lists_keep_exact_activatable_descendants() {
        let locator = |id| BackendLocator::new(":1.2", format!("/node/{id}"));
        let make = |id, role, name: Option<&str>| SemanticNode {
            runtime_id: RuntimeNodeId::new(id),
            backend_locator: locator(id),
            index_in_parent: None,
            role,
            name: name.map(str::to_owned),
            description: None,
            value: None,
            text_input_kind: None,
            states: vec![
                SemanticState::Enabled,
                SemanticState::Other("showing".into()),
            ],
            actions: Vec::new(),
            capabilities: Vec::new(),
            children: Vec::new(),
            truncations: Vec::new(),
            debug: Default::default(),
        };
        let action = |name: &str| SemanticAction {
            index: 0,
            name: name.to_owned(),
            description: None,
            keybinding: None,
        };
        let mut disclosure = make(6, SemanticRole::Button, Some("Open workspace"));
        disclosure.states.push(SemanticState::Collapsed);
        disclosure.states.push(SemanticState::Other("expandable".into()));
        disclosure.actions.push(action("expand"));
        let mut details = make(10, SemanticRole::Button, Some("Details"));
        details.actions.push(action("press"));
        let mut options = make(11, SemanticRole::Button, Some("Options"));
        options.actions.push(action("press"));
        let mut row = make(5, SemanticRole::Container, Some("Open workspace"));
        row.actions.push(action("press"));
        row.children.extend([disclosure, details, options]);
        let mut hidden = make(7, SemanticRole::Container, Some("Open workspace"));
        hidden.states = vec![SemanticState::Other("hidden".into())];
        hidden.actions.push(action("press"));
        let mut wrapper = make(4, SemanticRole::Container, None);
        wrapper.children.extend([row, hidden]);
        let mut item = make(3, SemanticRole::ListItem, Some("Open workspace"));
        item.children.push(wrapper);
        let mut navigation = make(2, SemanticRole::List, Some("Workspaces"));
        navigation.children.push(item);
        let mut choice = make(8, SemanticRole::List, Some("Mode"));
        let mut option = make(9, SemanticRole::ListItem, Some("Compact"));
        option.actions.push(action("select"));
        choice.children.push(option);
        let mut root = make(1, SemanticRole::Window, Some("Example"));
        root.children.extend([navigation, choice]);
        let cache = SemanticCache::from_snapshot(root).unwrap();
        let content = crate::content::ContentCatalog::analyze(&cache);
        let (scene, _, _, _) =
            build_contextual_view(&cache, PresentationMode::Transcompiled, &content).unwrap();

        let row = scene
            .element(scene.scene_id_for_locator(&locator(5)).unwrap())
            .unwrap();
        assert!(matches!(row.kind, SceneElementKind::Button { .. }));
        assert_eq!(intent_for_element(row), UiIntent::Activate);
        let row_id = row.binding.as_ref().unwrap().runtime_id;
        let operation = SemanticOperation::from_intent(row_id, UiIntent::Activate).unwrap();
        assert!(matches!(
            resolve_backend_operation(&scene, operation).unwrap(),
            BackendOperation::InvokeAction { locator: target, action }
                if target == locator(5) && action.name == "press"
        ));
        let disclosure = scene
            .element(scene.scene_id_for_locator(&locator(6)).unwrap())
            .unwrap();
        assert_eq!(intent_for_element(disclosure), UiIntent::Expand);
        for id in [10, 11] {
            assert!(scene.scene_id_for_locator(&locator(id)).is_some());
        }
        assert_eq!(scene.scene_id_for_locator(&locator(2)), None);
        assert_eq!(scene.scene_id_for_locator(&locator(3)), None);
        assert_eq!(scene.scene_id_for_locator(&locator(7)), None);
        assert!(!scene.elements.iter().any(|element| {
            matches!(element.kind, SceneElementKind::SelectionItem { .. })
                && element.label() == "Open workspace"
        }));
        let choice = scene
            .element(scene.scene_id_for_locator(&locator(8)).unwrap())
            .unwrap();
        assert_eq!(intent_for_element(choice), UiIntent::BeginChoice);
    }

    #[test]
    fn editable_combobox_remains_a_text_field_when_choice_discovery_runs() {
        let mut root = SemanticNode {
            runtime_id: RuntimeNodeId::new(1),
            backend_locator: BackendLocator::new(":1.2", "/window"),
            index_in_parent: None,
            role: SemanticRole::Window,
            name: Some("Window".to_owned()),
            description: None,
            value: None,
            text_input_kind: None,
            states: vec![SemanticState::Other("showing".to_owned())],
            actions: Vec::new(),
            capabilities: Vec::new(),
            children: Vec::new(),
            truncations: Vec::new(),
            debug: Default::default(),
        };
        root.children.push(SemanticNode {
            runtime_id: RuntimeNodeId::new(2),
            backend_locator: BackendLocator::new(":1.2", "/location"),
            index_in_parent: Some(0),
            role: SemanticRole::ComboBox,
            name: Some("Search or enter address".to_owned()),
            description: None,
            value: None,
            text_input_kind: Some(crate::semantic::TextInputKind::Plain),
            states: vec![SemanticState::Other("editable".to_owned())],
            actions: Vec::new(),
            capabilities: vec![SemanticCapability::EditText],
            children: Vec::new(),
            truncations: Vec::new(),
            debug: Default::default(),
        });
        let cache = SemanticCache::from_snapshot(root).unwrap();
        let content = crate::content::ContentCatalog::analyze(&cache);
        let (scene, _, _, _) =
            build_contextual_view(&cache, PresentationMode::Transcompiled, &content).unwrap();
        let field = scene.elements.iter().find(|element| {
            matches!(
                element.kind,
                SceneElementKind::Field { ref label, .. }
                    if label == "Search or enter address"
            )
        });
        assert!(field.is_some());
        assert_eq!(
            field
                .and_then(|element| element.binding.as_ref())
                .map(|binding| binding.capability),
            Some(InteractionCapability::EditText)
        );
    }

    #[test]
    fn editable_combobox_child_remains_a_text_field_when_choice_discovery_runs() {
        let mut root = SemanticNode {
            runtime_id: RuntimeNodeId::new(1),
            backend_locator: BackendLocator::new(":1.2", "/window"),
            index_in_parent: None,
            role: SemanticRole::Window,
            name: Some("Window".to_owned()),
            description: None,
            value: None,
            text_input_kind: None,
            states: vec![SemanticState::Other("showing".to_owned())],
            actions: Vec::new(),
            capabilities: Vec::new(),
            children: Vec::new(),
            truncations: Vec::new(),
            debug: Default::default(),
        };
        let mut combo = root.clone();
        combo.runtime_id = RuntimeNodeId::new(2);
        combo.backend_locator = BackendLocator::new(":1.2", "/location");
        combo.index_in_parent = Some(0);
        combo.role = SemanticRole::ComboBox;
        combo.name = None;
        combo.states = vec![SemanticState::Other("focusable".to_owned())];
        let mut input = combo.clone();
        input.runtime_id = RuntimeNodeId::new(3);
        input.backend_locator = BackendLocator::new(":1.2", "/location/input");
        input.role = SemanticRole::TextInput;
        input.name = Some("Search or enter address".to_owned());
        input.value = Some("https://example.invalid/".to_owned());
        input.text_input_kind = Some(crate::semantic::TextInputKind::Plain);
        input.capabilities = vec![SemanticCapability::EditText];
        input.children.clear();
        combo.children = vec![input];
        root.children.push(combo);

        let cache = SemanticCache::from_snapshot(root).unwrap();
        let content = crate::content::ContentCatalog::analyze(&cache);
        let (scene, _, _, _) =
            build_contextual_view(&cache, PresentationMode::Transcompiled, &content).unwrap();
        let field = scene.elements.iter().find(|element| {
            matches!(
                element.kind,
                SceneElementKind::Field { ref label, .. }
                    if label == "Search or enter address"
            )
        });

        assert_eq!(
            field
                .and_then(|element| element.binding.as_ref())
                .map(|binding| (binding.backend_locator.object_path(), binding.capability)),
            Some(("/location/input", InteractionCapability::EditText))
        );
    }

    #[test]
    fn mouse_activation_uses_toggle_intent_for_toggle_controls() {
        assert_eq!(
            intent_for_element(&element(
                SemanticRole::CheckBox,
                SceneElementKind::Checkbox {
                    label: "Enabled".to_owned(),
                    checked: false,
                },
                InteractionCapability::Toggle,
            )),
            UiIntent::Toggle
        );
        assert_eq!(
            intent_for_element(&element(
                SemanticRole::Button,
                SceneElementKind::Button {
                    label: "Apply".to_owned(),
                },
                InteractionCapability::Activate,
            )),
            UiIntent::Activate
        );
        assert_eq!(
            intent_for_element(&element(
                SemanticRole::TextInput,
                SceneElementKind::Field {
                    label: "Username".to_owned(),
                    display: "alice".to_owned(),
                    input_kind: crate::semantic::TextInputKind::Plain,
                },
                InteractionCapability::EditText,
            )),
            UiIntent::BeginEdit
        );
    }

    #[test]
    fn focus_history_retains_only_exact_current_scope_members() {
        let mut application = SemanticNode {
            runtime_id: RuntimeNodeId::new(1),
            backend_locator: BackendLocator::new(":1.2", "/app"),
            index_in_parent: None,
            role: SemanticRole::Application,
            name: Some("App".into()),
            description: None,
            value: None,
            text_input_kind: None,
            states: vec![],
            actions: vec![],
            capabilities: vec![],
            children: vec![],
            truncations: vec![],
            debug: Default::default(),
        };
        let mut window = application.clone();
        window.runtime_id = RuntimeNodeId::new(2);
        window.backend_locator = BackendLocator::new(":1.2", "/window");
        window.role = SemanticRole::Window;
        window.name = Some("Window".into());
        window.states = vec![SemanticState::Other("showing".into())];
        let mut button = application.clone();
        button.runtime_id = RuntimeNodeId::new(3);
        button.backend_locator = BackendLocator::new(":1.2", "/button");
        button.role = SemanticRole::Button;
        button.name = Some("Current".into());
        window.children.push(button);
        application.children.push(window);
        let cache = SemanticCache::from_snapshot(application).unwrap();
        let scopes = InteractionScopes::analyze(
            &cache,
            &crate::semantic::RelationalSemanticGraph::new(&cache),
        );
        let window_id = cache
            .runtime_id(&BackendLocator::new(":1.2", "/window"))
            .unwrap();
        let button_id = cache
            .runtime_id(&BackendLocator::new(":1.2", "/button"))
            .unwrap();
        let window_scope = InteractionScopeId(window_id);
        let vanished_id = (1..)
            .map(RuntimeNodeId::new)
            .find(|id| cache.node(*id).is_none())
            .unwrap();
        let vanished_scope = InteractionScopeId(vanished_id);
        let mut history = HashMap::from([
            (
                window_scope,
                FocusAnchor {
                    scene_id: SceneElementId::new(3),
                    runtime_id: button_id,
                    locator: BackendLocator::new(":1.2", "/button"),
                },
            ),
            (
                vanished_scope,
                FocusAnchor {
                    scene_id: SceneElementId::new(99),
                    runtime_id: vanished_id,
                    locator: BackendLocator::new(":1.2", "/gone"),
                },
            ),
        ]);

        prune_scope_focus_history(&mut history, &scopes, &cache);

        assert_eq!(history.len(), 1);
        assert_eq!(history[&window_scope].locator.object_path(), "/button");
        history.get_mut(&window_scope).unwrap().locator =
            BackendLocator::new(":1.2", "/replacement");
        prune_scope_focus_history(&mut history, &scopes, &cache);
        assert!(history.is_empty());
    }

    #[test]
    fn rejected_parent_selection_is_reported_without_local_refresh_or_state_change() {
        let error = BackendError::SelectionRejected {
            node_id: "container".to_owned(),
            index: 3,
        };
        assert_eq!(
            operation_error_status(&error),
            ("Selection was rejected by application".to_owned(), false)
        );
    }

    #[test]
    fn continuation_status_uses_task_language_without_internal_taxonomy() {
        let confirmed =
            transition_status(TransitionOutcome::Confirmed, "Tools", UiIntent::OpenMenu);
        let timeout = transition_status(
            TransitionOutcome::Timeout,
            "Open modal dialog",
            UiIntent::Activate,
        );
        let stale = transition_status(
            TransitionOutcome::Stale,
            "Realized descendant toggle",
            UiIntent::Toggle,
        );

        assert_eq!(confirmed, "Opened menu \"Tools\"");
        assert_eq!(
            timeout,
            "Action for \"Open modal dialog\" was not confirmed; current interface is shown"
        );
        assert_eq!(
            stale,
            "Control changed; choose \"Realized descendant toggle\" again from the current interface"
        );
        assert_eq!(
            current_command_unavailable_status(),
            "Command is no longer available; choose from the current interface"
        );
        for status in [confirmed, timeout, stale] {
            assert!(!status.contains("BackendLocator"));
            assert!(!status.contains("RuntimeNodeId"));
            assert!(!status.contains("InteractionScope"));
            assert!(!status.contains("observation deadline"));
            assert!(!status.contains("authoritative transition"));
        }
    }

    #[test]
    fn text_commit_discards_target_echoes_including_unknown_legacy_signals() {
        let target = BackendLocator::new(":1.2", "/input");
        let other = BackendLocator::new(":1.2", "/status");
        let mut events = vec![
            NormalizedEvent::TextChanged {
                locator: target.clone(),
                change: "insert".to_owned(),
                start: 0,
                length: 4,
            },
            NormalizedEvent::Unknown {
                locator: target.clone(),
                interface: "org.a11y.atspi.Event.Object".to_owned(),
                member: "PropertyChange".to_owned(),
            },
            NormalizedEvent::NodePropertyChanged {
                locator: other.clone(),
                property: "accessible-name".to_owned(),
            },
        ];

        discard_target_echoes(&mut events, &target);

        assert_eq!(events.len(), 1);
        assert!(event_targets(&events[0], &other));
    }

    #[test]
    fn unrelated_property_change_is_not_an_edit_conflict() {
        let locator = BackendLocator::new(":1.2", "/input");
        assert!(!event_is_text_value_change(
            &NormalizedEvent::NodePropertyChanged {
                locator: locator.clone(),
                property: "accessible-name".to_owned(),
            }
        ));
        assert!(event_is_text_value_change(
            &NormalizedEvent::NodePropertyChanged {
                locator,
                property: "accessible-value".to_owned(),
            }
        ));
    }

    #[test]
    fn bootstrap_cache_residency_events_do_not_force_a_second_snapshot() {
        let root = SemanticNode {
            runtime_id: RuntimeNodeId::new(1),
            backend_locator: BackendLocator::new(":1.2", "/root"),
            index_in_parent: None,
            role: SemanticRole::Application,
            name: Some("root".to_owned()),
            description: None,
            value: None,
            text_input_kind: None,
            states: Vec::new(),
            actions: Vec::new(),
            capabilities: Vec::new(),
            children: Vec::new(),
            truncations: Vec::new(),
            debug: crate::semantic::DebugInfo::default(),
        };
        let cache = SemanticCache::from_snapshot(root).unwrap();
        assert!(!event_requires_refresh(
            &cache,
            &NormalizedEvent::CacheAdded {
                locator: BackendLocator::new(":1.2", "/root")
            }
        ));
        assert!(!event_requires_refresh(
            &cache,
            &NormalizedEvent::CacheRemoved {
                locator: BackendLocator::new(":1.2", "/not-cached")
            }
        ));
        assert!(event_requires_refresh(
            &cache,
            &NormalizedEvent::CacheAdded {
                locator: BackendLocator::new(":1.2", "/new")
            }
        ));
    }

    #[test]
    fn choice_scene_label_tracks_gui_confirmation_without_using_popup_lifecycle() {
        let choice = SemanticChoice {
            owner: RuntimeNodeId::new(1),
            current: Some(RuntimeNodeId::new(3)),
            current_source: "public_state",
            options: ChoiceOptions::Available(vec![
                ChoiceOption {
                    runtime_id: RuntimeNodeId::new(2),
                    label: "Alpha".to_owned(),
                    selected: false,
                    enabled: true,
                    selection: None,
                },
                ChoiceOption {
                    runtime_id: RuntimeNodeId::new(3),
                    label: "Beta".to_owned(),
                    selected: true,
                    enabled: true,
                    selection: None,
                },
            ]),
            disclosure: DisclosureRequirement::NotRequired,
            dismiss: DismissBehavior::NotApplicable,
            completeness: CollectionCompleteness::Complete,
        };
        assert_eq!(choice_scene_label(&choice, "Alpha"), "Choice: Beta");
        assert_eq!(choice_scene_label(&choice, "Theme"), "Theme: Beta");
    }

    #[test]
    fn completed_search_status_distinguishes_source_from_exposed_content() {
        let complete = completed_search_status(
            crate::content::SearchProgress {
                scanned_blocks: 17,
                total_blocks: Some(17),
                text_rpcs: 2,
            },
            4,
            100,
        );
        assert!(complete.starts_with("Full search complete"));

        let partial = completed_search_status(
            crate::content::SearchProgress {
                scanned_blocks: 17,
                total_blocks: None,
                text_rpcs: 0,
            },
            4,
            100,
        );
        assert!(partial.starts_with("Exposed semantic content exhausted"));
        assert!(partial.contains("coverage partial or unknown"));
        assert!(!partial.contains("Full search complete"));
    }

    #[test]
    fn adjacent_content_gaps_are_compacted_without_claiming_complete_coverage() {
        let unavailable = "[text unavailable through the application's accessibility interface]";
        let compressed = compress_degradation_lines(vec![
            "Heading".into(),
            unavailable.into(),
            format!("• {unavailable}"),
            "Available paragraph".into(),
            unavailable.into(),
        ]);
        assert_eq!(
            compressed,
            vec![
                "Heading",
                "[… 2 inaccessible semantic blocks …]",
                "Available paragraph",
                "[… unavailable …]",
            ]
        );
    }

    #[test]
    fn inline_materialization_tracks_viewport_and_remains_bounded() {
        let small = inline_materialization_budget(8, 0);
        let large = inline_materialization_budget(30, 12);
        let capped = inline_materialization_budget(u16::MAX, u16::MAX);
        assert_eq!(small.visible_blocks, 8);
        assert!(large.visible_blocks > small.visible_blocks);
        assert_eq!(capped.visible_blocks, 128);
        assert!(capped.paragraph_ranges_per_source <= 128);
    }
}
