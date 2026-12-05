use std::time::Duration;

use super::{
    ApplicationRef, AtspiBackend, BackendError, BootstrapResult, BootstrapStrategy, DocumentProbe,
    EventSubscription, InspectOptions, RelationEnrichmentMetrics, SelectionMembershipOutcome,
    SelectionMutation, TextRangeRead,
    atspi::{ComplexTextMutation, ModalityMetadataProbe, ValueMutation},
};
use crate::{
    modality::{CancellationToken, acquisition::SemanticVisualRegion},
    semantic::{
        BackendLocator, RuntimeNodeId, SemanticAction, SemanticCache, SemanticNode, SemanticRole,
    },
};

#[cfg(target_os = "macos")]
use super::macos_ax::{MacAxBackend as NativeBackend, MacAxError as NativeError};
#[cfg(windows)]
use super::windows_uia::{WindowsUiaBackend as NativeBackend, WindowsUiaError as NativeError};
#[cfg(any(target_os = "macos", windows))]
use super::{BootstrapMetrics, BootstrapUsed};

#[cfg(windows)]
const WINDOWS_TEXT_READBACK_TIMEOUT: Duration = Duration::from_secs(5);

/// The desktop transport used by the shared semantic TUI runtime.
#[derive(Clone)]
pub enum DesktopBackend {
    Atspi(AtspiBackend),
    #[cfg(any(target_os = "macos", windows))]
    Native(NativeBackend, Duration),
}

impl From<AtspiBackend> for DesktopBackend {
    fn from(backend: AtspiBackend) -> Self {
        Self::Atspi(backend)
    }
}

macro_rules! atspi_operations {
    ($(fn $name:ident($($arg:ident: $argument:ty),*) -> $result:ty;)*) => {
        $(pub(crate) async fn $name(&self, $($arg: $argument),*) -> Result<$result, BackendError> {
            match self {
                Self::Atspi(backend) => backend.$name($($arg),*).await,
                #[cfg(any(target_os = "macos", windows))]
                Self::Native(..) => Err(BackendError::UnsupportedDesktopOperation(stringify!($name))),
            }
        })*
    };
}

impl DesktopBackend {
    pub async fn connect(timeout: Duration) -> Result<Self, BackendError> {
        #[cfg(any(target_os = "macos", windows))]
        {
            let backend = call_native(move || NativeBackend::connect(timeout)).await?;
            Ok(Self::Native(backend, timeout))
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            AtspiBackend::connect(timeout).await.map(Self::Atspi)
        }
    }

    pub(crate) fn as_atspi(&self) -> Option<&AtspiBackend> {
        match self {
            Self::Atspi(backend) => Some(backend),
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(..) => None,
        }
    }

    pub(crate) fn operation_timeout(&self) -> Duration {
        match self {
            Self::Atspi(backend) => backend.operation_timeout(),
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(_, timeout) => *timeout,
        }
    }

    pub async fn applications(&self) -> Result<Vec<ApplicationRef>, BackendError> {
        match self {
            Self::Atspi(backend) => backend.applications().await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(backend, _) => {
                let backend = backend.clone();
                call_native(move || backend.applications()).await
            }
        }
    }

    pub fn select_application<'a>(
        applications: &'a [ApplicationRef],
        name: Option<&str>,
        index: Option<usize>,
    ) -> Result<&'a ApplicationRef, BackendError> {
        AtspiBackend::select_application(applications, name, index)
    }

    pub(crate) async fn subscribe_events(
        &self,
        application: &ApplicationRef,
        capacity: usize,
    ) -> Result<EventSubscription, BackendError> {
        match self {
            Self::Atspi(backend) => backend.subscribe_events(application, capacity).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(..) => Ok(EventSubscription::unavailable(capacity)),
        }
    }

    pub(crate) async fn bootstrap_application(
        &self,
        application: &ApplicationRef,
        options: InspectOptions,
        strategy: BootstrapStrategy,
    ) -> Result<BootstrapResult, BackendError> {
        match self {
            Self::Atspi(backend) => {
                backend
                    .bootstrap_application(application, options, strategy)
                    .await
            }
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(backend, _) => {
                if strategy == BootstrapStrategy::Cache {
                    return Err(BackendError::UnsupportedDesktopOperation(
                        "AT-SPI cache bootstrap",
                    ));
                }
                let started = std::time::Instant::now();
                let backend = backend.clone();
                let locator = application.backend_locator.clone();
                let root = call_native(move || backend.inspect(&locator, options)).await?;
                fn count(node: &SemanticNode) -> usize {
                    1 + node.children.iter().map(count).sum::<usize>()
                }
                Ok(BootstrapResult {
                    metrics: BootstrapMetrics {
                        walk: None,
                        strategy: BootstrapUsed::Walk,
                        node_count: count(&root),
                        cache_format: None,
                        cache_items: 0,
                        cache_rpc: Duration::ZERO,
                        enrichment: Duration::ZERO,
                        enrichment_rpc_count: 0,
                        reconstruction: Duration::ZERO,
                        total: started.elapsed(),
                        orphans_ignored: 0,
                        fallback_reason: None,
                    },
                    root,
                })
            }
        }
    }

    pub(crate) async fn locator_owner_available(
        &self,
        locator: &BackendLocator,
    ) -> Result<bool, BackendError> {
        match self {
            Self::Atspi(backend) => backend.locator_owner_available(locator).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(backend, _) => {
                let (backend, locator) = (backend.clone(), locator.clone());
                call_native(move || backend.is_owner_alive(&locator)).await
            }
        }
    }

    pub(crate) async fn refresh_node(
        &self,
        locator: &BackendLocator,
        verbose: bool,
    ) -> Result<SemanticNode, BackendError> {
        match self {
            Self::Atspi(backend) => backend.refresh_node(locator, verbose).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(backend, _) => {
                let (backend, locator) = (backend.clone(), locator.clone());
                call_native(move || backend.refresh_node(&locator, verbose)).await
            }
        }
    }

    pub(crate) async fn refresh_subtree(
        &self,
        locator: &BackendLocator,
        options: InspectOptions,
    ) -> Result<SemanticNode, BackendError> {
        match self {
            Self::Atspi(backend) => backend.refresh_subtree(locator, options).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(backend, _) => {
                let (backend, locator) = (backend.clone(), locator.clone());
                call_native(move || backend.refresh_subtree(&locator, options)).await
            }
        }
    }

    pub(crate) async fn enrich_relations(
        &self,
        cache: &mut SemanticCache,
        candidates: &[RuntimeNodeId],
    ) -> RelationEnrichmentMetrics {
        match self {
            Self::Atspi(backend) => backend.enrich_relations(cache, candidates).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(..) => RelationEnrichmentMetrics::default(),
        }
    }

    pub(crate) async fn read_authoritative_text(
        &self,
        locator: &BackendLocator,
    ) -> Result<String, BackendError> {
        match self {
            Self::Atspi(backend) => backend.read_authoritative_text(locator).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(backend, _) => {
                let (backend, locator) = (backend.clone(), locator.clone());
                call_native(move || backend.read_text(&locator)).await
            }
        }
    }

    pub(crate) async fn read_complete_multiline_text(
        &self,
        locator: &BackendLocator,
    ) -> Result<String, BackendError> {
        match self {
            Self::Atspi(backend) => backend.read_complete_multiline_text(locator).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(..) => self.read_authoritative_text(locator).await,
        }
    }

    pub(crate) async fn read_semantic_text_block(
        &self,
        locator: &BackendLocator,
    ) -> Result<TextRangeRead, BackendError> {
        match self {
            Self::Atspi(backend) => backend.read_semantic_text_block(locator).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(..) => {
                let text = self.read_authoritative_text(locator).await?;
                Ok(TextRangeRead {
                    start: 0,
                    end: text.chars().count() as i32,
                    text,
                })
            }
        }
    }

    pub(crate) async fn deliver_text(
        &self,
        locator: &BackendLocator,
        expected: Option<&str>,
        requested: &str,
    ) -> Result<(), BackendError> {
        match self {
            Self::Atspi(backend) => {
                if let Some(expected) = expected
                    && backend.read_authoritative_text(locator).await? != expected
                {
                    return Err(BackendError::ComplexTextConflict(locator.encode()));
                }
                backend.deliver_set_text_contents(locator, requested).await
            }
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(backend, _) => {
                let (backend, target) = (backend.clone(), locator.clone());
                let expected = expected.map(str::to_owned);
                let requested = requested.to_owned();
                let result = tokio::task::spawn_blocking(move || {
                    backend.deliver_set_text(&target, expected.as_deref(), &requested)
                })
                .await
                .map_err(|_| {
                    BackendError::NativeAccessibility("Accessibility worker stopped".into())
                })?;
                result.map_err(|error| match error {
                    NativeError::TextConflict => {
                        BackendError::ComplexTextConflict(locator.encode())
                    }
                    _ => BackendError::NativeAccessibility(error.to_string()),
                })
            }
        }
    }

    pub(crate) async fn replace_complete_multiline_text(
        &self,
        locator: &BackendLocator,
        expected: &str,
        candidate: &str,
    ) -> Result<ComplexTextMutation, BackendError> {
        match self {
            Self::Atspi(backend) => {
                backend
                    .replace_complete_multiline_text(locator, expected, candidate)
                    .await
            }
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(..) => {
                self.deliver_text(locator, Some(expected), candidate)
                    .await?;
                #[cfg(windows)]
                let resulting = self
                    .wait_for_windows_text_readback(locator, candidate)
                    .await?;
                #[cfg(target_os = "macos")]
                let resulting = {
                    let deadline = tokio::time::Instant::now() + Duration::from_millis(750);
                    loop {
                        let text = self.read_authoritative_text(locator).await?;
                        if text == candidate {
                            break text;
                        }
                        if tokio::time::Instant::now() >= deadline {
                            return Err(BackendError::TextUpdateNotVerified(locator.encode()));
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                };
                Ok(ComplexTextMutation {
                    requested: candidate.to_owned(),
                    resulting,
                })
            }
        }
    }

    #[cfg(windows)]
    pub(crate) async fn wait_for_windows_text_readback(
        &self,
        locator: &BackendLocator,
        desired: &str,
    ) -> Result<String, BackendError> {
        wait_for_windows_text_readback_with_timeout(
            locator,
            desired,
            WINDOWS_TEXT_READBACK_TIMEOUT,
            || self.read_authoritative_text(locator),
        )
        .await
    }

    pub(crate) async fn do_action(
        &self,
        locator: &BackendLocator,
        action: &SemanticAction,
    ) -> Result<SemanticAction, BackendError> {
        match self {
            Self::Atspi(backend) => backend.do_action(&locator.encode(), action.index).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(..) => self.do_action_by_name(locator, &action.name).await,
        }
    }

    pub(crate) async fn do_action_by_name(
        &self,
        locator: &BackendLocator,
        name: &str,
    ) -> Result<SemanticAction, BackendError> {
        match self {
            Self::Atspi(backend) => backend.do_action_by_name(&locator.encode(), name).await,
            #[cfg(any(target_os = "macos", windows))]
            Self::Native(backend, _) => {
                let (backend, target, name) = (backend.clone(), locator.clone(), name.to_owned());
                call_native(move || backend.invoke_action(&target, &name)).await
            }
        }
    }

    atspi_operations! {
        fn adjust_value(locator: &BackendLocator, increase: bool) -> ValueMutation;
        fn set_value(locator: &BackendLocator, expected: f64, requested: f64) -> ValueMutation;
        fn value_parameters(locator: &BackendLocator) -> (f64, f64, f64);
        fn read_public_value_domain(locator: &BackendLocator) -> (f64, f64, f64, f64);
        fn text_selections(locator: &BackendLocator) -> Vec<(i32, i32)>;
        fn replace_text_range(locator: &BackendLocator, expected: &str, start: usize, end: usize, text: &str) -> String;
        fn read_public_selection(locator: &BackendLocator, cancel: Option<&CancellationToken>) -> Vec<BackendLocator>;
        fn set_child_selected(parent: &BackendLocator, child: &BackendLocator, selected: bool) -> SelectionMembershipOutcome;
        fn select_current_item(collection: &BackendLocator, target: &BackendLocator, role: &SemanticRole, action: Option<&str>) -> SelectionMutation;
        fn current_item_is_selected(collection: &BackendLocator, target: &BackendLocator, role: &SemanticRole, action: bool) -> bool;
        fn switch_current_page(tab_list: &BackendLocator, target: &BackendLocator, action: Option<&str>) -> SelectionMutation;
        fn current_page_tab_is_current(tab_list: &BackendLocator, target: &BackendLocator, action: bool) -> bool;
        fn select_current_table_row(table: &BackendLocator, cell: &BackendLocator) -> SelectionMutation;
        fn current_table_row_is_selected(table: &BackendLocator, cell: &BackendLocator) -> bool;
        fn current_table_cell_position(table: &BackendLocator, cell: &BackendLocator) -> (usize, usize);
        fn current_table_cell_structure(table: &BackendLocator, cell: &BackendLocator) -> (usize, usize, Option<usize>, Option<usize>);
        fn probe_document(locator: &BackendLocator) -> DocumentProbe;
        fn probe_modality_metadata(locator: &BackendLocator) -> ModalityMetadataProbe;
        fn static_visual_region(locator: &BackendLocator) -> SemanticVisualRegion;
        fn read_content_paragraphs(locator: &BackendLocator, start: i32, ranges: usize) -> (i32, Vec<TextRangeRead>);
    }
}

#[cfg(windows)]
async fn wait_for_windows_text_readback_with_timeout<F>(
    locator: &BackendLocator,
    desired: &str,
    timeout: Duration,
    mut read: impl FnMut() -> F,
) -> Result<String, BackendError>
where
    F: std::future::Future<Output = Result<String, BackendError>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    tokio::time::timeout_at(deadline, async {
        loop {
            let observed = read().await?;
            if observed == desired && tokio::time::Instant::now() < deadline {
                return Ok(observed);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .map_err(|_| BackendError::TextUpdateNotVerified(locator.encode()))?
}

#[cfg(any(target_os = "macos", windows))]
async fn call_native<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, NativeError> + Send + 'static,
) -> Result<T, BackendError> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| BackendError::NativeAccessibility("Accessibility worker stopped".into()))?
        .map_err(|error| BackendError::NativeAccessibility(error.to_string()))
}

#[cfg(all(test, windows))]
mod windows_text_readback_tests {
    use super::*;
    use std::future::{pending, ready};

    #[tokio::test]
    async fn windows_readback_waits_for_an_exact_value_past_the_old_deadline() {
        let locator = BackendLocator::new(":1.2", "/test");
        let started = tokio::time::Instant::now();
        let mut reads = 0;
        let observed = wait_for_windows_text_readback_with_timeout(
            &locator,
            "first\nsecond\n",
            WINDOWS_TEXT_READBACK_TIMEOUT,
            || {
                reads += 1;
                let text = if started.elapsed() < Duration::from_millis(850) {
                    "first\nsecond"
                } else {
                    "first\nsecond\n"
                };
                ready(Ok(text.to_owned()))
            },
        )
        .await
        .unwrap();

        assert!(reads > 1);
        assert_eq!(observed, "first\nsecond\n");
    }

    #[tokio::test]
    async fn windows_readback_rejects_a_persistent_mismatch() {
        let locator = BackendLocator::new(":1.2", "/test");
        let result = wait_for_windows_text_readback_with_timeout(
            &locator,
            "requested ",
            Duration::from_millis(40),
            || ready(Ok("requested".to_owned())),
        )
        .await;

        assert!(matches!(
            result,
            Err(BackendError::TextUpdateNotVerified(_))
        ));
    }

    #[tokio::test]
    async fn windows_readback_deadline_bounds_an_in_flight_read() {
        let locator = BackendLocator::new(":1.2", "/test");
        let result = wait_for_windows_text_readback_with_timeout(
            &locator,
            "requested",
            Duration::from_millis(40),
            pending,
        )
        .await;

        assert!(matches!(
            result,
            Err(BackendError::TextUpdateNotVerified(_))
        ));
    }
}
