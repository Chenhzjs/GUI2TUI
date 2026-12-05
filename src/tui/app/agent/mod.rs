//! Optional decision-client adapter over the shared TUI application.

mod document;
mod execution;
mod navigation;

pub use execution::{AgentExecutionError, AgentObservation};

use super::TuiApplication;
use crate::semantic::BackendLocator;

impl TuiApplication {
    /// Identifies the selected application for the separate workflow runtime.
    pub fn workflow_application_locator(&self) -> Option<&BackendLocator> {
        (self.is_available()
            && self.accepts_application_selector_shortcut()
            && self.modality_task.is_none()
            && self.capture_task.is_none()
            && !self.external_text_requested)
            .then_some(&self.application_locator)
    }

    pub fn workflow_application_id(&self) -> Option<String> {
        self.workflow_application_locator()
            .map(BackendLocator::encode)
    }
}
