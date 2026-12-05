//! Child workflow console and its result handoff.
use std::{path::Path, time::Duration};

use gui2tui::runtime::signals::{RuntimeSignal, RuntimeSignals};

pub(super) async fn run_workflow_center(
    client: &Path,
    bridge: &Path,
    application_args: &[String; 2],
    bridge_options: &[String],
    signals: &mut RuntimeSignals,
) -> (String, bool) {
    let report_dir = match tempfile::Builder::new()
        .prefix("gui2tui-workflow-")
        .tempdir()
    {
        Ok(directory) => directory,
        Err(_) => {
            return (
                "Cannot create a private workflow outcome directory".into(),
                false,
            );
        }
    };
    let report = report_dir.path().join("outcome.json");
    let mut command = tokio::process::Command::new(client);
    command
        .arg("--result-file")
        .arg(&report)
        .arg("--bridge")
        .arg(bridge)
        .args(application_args)
        .args(["--spatial-tui", "--session", "desktop"])
        .args(bridge_options)
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return ("Workflow center not installed. Install a compatible Jev console client, or set --workflow-client. Normal TUI use does not need it.".into(), false),
    };
    loop {
        tokio::select! {
            status = child.wait() => {
                let message = match status {
                    Ok(status) if status.success() => "Workflow center closed. Checkpoints are not independent task completion.",
                    _ => "Workflow center stopped. No automatic replay; inspect its recorded result before a new run.",
                };
                let summary = std::fs::File::open(&report).ok().and_then(|file| {
                    serde_json::from_reader::<_, serde_json::Value>(file).ok()
                }).filter(|value| value["version"] == "jev.workflow.ui-result.v1")
                    .map(|value| {
                        let status = value["status"].as_str().unwrap_or("unknown");
                        let reason: String = value["reason"].as_str().unwrap_or("").chars()
                            .filter(|c| !c.is_control()).take(180).collect();
                        format!("Workflow: {status}; {reason}. Independent task completion not established.")
                    });
                return (summary.unwrap_or_else(|| message.into()), false);
            }
            signal = signals.recv() => match signal {
                RuntimeSignal::Stop => {
                    #[cfg(unix)]
                    if let Some(pid) = child.id().and_then(|id| rustix::process::Pid::from_raw(id as i32)) {
                        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
                    }
                    #[cfg(windows)]
                    let _ = child.start_kill();
                    // The client closes its owned bridge before returning.
                    if tokio::time::timeout(Duration::from_secs(15), child.wait()).await.is_err() {
                        let _ = child.kill().await;
                    }
                    return ("Workflow interrupted; no automatic replay".into(), true);
                }
                RuntimeSignal::Suspend => {
                    let _ = gui2tui::runtime::signals::suspend_current_process();
                }
                _ => {}
            }
        }
    }
}
