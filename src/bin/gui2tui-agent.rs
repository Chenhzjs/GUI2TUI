//! Development JSON-lines interface. One persistent runtime owns all authority.
use clap::{ArgGroup, Parser};
use gui2tui::{
    backend::{AtspiBackend, BootstrapStrategy, DesktopBackend, InspectOptions},
    product::headless::{SessionChoice, select_at_process_start},
    semantic::BackendLocator,
    transcompile::PresentationMode,
    tui::app::{AgentObservation, TuiApplication},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    error::Error,
    io::{self, BufRead, Write},
    time::Duration,
};

#[derive(Parser)]
#[command(
    about = "Development Accessibility observation and exact-operation JSONL bridge",
    group(ArgGroup::new("application_selection").required(true))
)]
struct Cli {
    /// Opt-in private relation archive, shared with Human/Agent. No automatic exploration.
    #[arg(long, requires = "relation_context")]
    relation_store: Option<std::path::PathBuf>,
    /// Explicit environment/version namespace; change it when requalifying history.
    #[arg(long, requires = "relation_store")]
    relation_context: Option<String>,
    /// Select a uniquely matching public application or window name.
    #[arg(long, group = "application_selection")]
    app: Option<String>,
    /// Exact Windows UIA or AT-SPI application identity. Never rebind by name.
    #[arg(long, group = "application_selection", value_parser = parse_application_id)]
    application_id: Option<BackendLocator>,
    /// Exact macOS process incarnation in decimal PID:START format.
    #[cfg(target_os = "macos")]
    #[arg(long, group = "application_selection", value_parser = parse_macos_app_process)]
    macos_app_process: Option<MacApplicationProcess>,
    /// Explicit experimental Human spatial TUI projection; full exports remain available.
    #[arg(long)]
    spatial_tui: bool,
    /// Independent AT-SPI sibling metadata reads; never limits exported nodes.
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u16).range(1..=32))]
    ax_read_concurrency: u16,
    /// Optional shared research organization; does not change facts or authority.
    #[arg(long, value_enum, default_value = "off")]
    decision_annotations: gui2tui::transcompile::document::annotations::AnnotationMode,
    /// Select the current desktop or a Linux-only managed session.
    #[arg(long, value_enum)]
    session: Option<SessionChoice>,
    #[arg(long, default_value_t = 10000)]
    max_nodes: usize,
    #[arg(long, default_value_t = 64)]
    max_depth: usize,
    #[arg(long, default_value_t = 5000)]
    timeout_ms: u64,
    #[arg(long, default_value_t = 262144)]
    max_edit_bytes: usize,
}
fn parse_application_id(value: &str) -> Result<BackendLocator, String> {
    BackendLocator::decode(value).map_err(|error| error.to_string())
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MacApplicationProcess {
    pid: i32,
    start: u64,
}

#[cfg(target_os = "macos")]
fn parse_macos_app_process(value: &str) -> Result<MacApplicationProcess, String> {
    let invalid = "Expected a positive macOS process ID and start stamp as PID:START";
    let (pid, start) = value.split_once(':').ok_or(invalid)?;
    let pid = pid.parse::<i32>().map_err(|_| invalid)?;
    let start = start.parse::<u64>().map_err(|_| invalid)?;
    if pid <= 0 || start == 0 {
        return Err(invalid.into());
    }
    Ok(MacApplicationProcess { pid, start })
}

#[cfg(target_os = "macos")]
fn select_macos_app_process(
    applications: &[gui2tui::backend::ApplicationRef],
    process: MacApplicationProcess,
) -> io::Result<&gui2tui::backend::ApplicationRef> {
    let mut matches = applications.iter().filter(|application| {
        application
            .backend_locator
            .as_macos_ax()
            .is_some_and(|locator| {
                locator.process_id == process.pid && locator.process_start == process.start
            })
    });
    let application = matches
        .next()
        .ok_or_else(|| io::Error::other("Exact macOS application process is no longer present"))?;
    if matches.next().is_some() {
        return Err(io::Error::other(
            "Exact macOS application process is ambiguous",
        ));
    }
    Ok(application)
}

#[cfg(test)]
mod exact_application_tests {
    use super::*;

    #[test]
    fn exact_locator_and_name_are_explicit_alternatives() {
        let locator = BackendLocator::new(":1.42", "/org/a11y/atspi/accessible/root");
        let encoded = locator.encode();
        let exact = Cli::try_parse_from(["gui2tui-agent", "--application-id", &encoded]).unwrap();
        assert_eq!(exact.application_id, Some(locator));
        assert!(
            Cli::try_parse_from([
                "gui2tui-agent",
                "--app",
                "old name",
                "--application-id",
                &encoded
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["gui2tui-agent", "--application-id", "invalid"]).is_err());
        assert!(Cli::try_parse_from(["gui2tui-agent"]).is_err());
        assert!(Cli::try_parse_from(["gui2tui-agent", "--app", "current public name"]).is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_handoff_selects_only_the_exact_process_incarnation() {
        use gui2tui::{backend::ApplicationRef, semantic::MacAxLocator};

        let args = ["gui2tui-agent", "--macos-app-process", "42:1234"];
        let process = Cli::try_parse_from(args)
            .unwrap()
            .macos_app_process
            .unwrap();
        assert!(Cli::try_parse_from(args.into_iter().chain(["--app", "Editor"])).is_err());
        assert!(Cli::try_parse_from(["gui2tui-agent", "--macos-app-process", "42:0"]).is_err());

        let application = ApplicationRef {
            index: 1,
            name: "Editor".into(),
            backend_locator: BackendLocator::macos_ax(MacAxLocator {
                process_id: 42,
                process_start: 1234,
                session: 7,
                element: 3,
            }),
        };
        assert_eq!(
            select_macos_app_process(std::slice::from_ref(&application), process)
                .unwrap()
                .backend_locator,
            application.backend_locator,
        );
        let restarted = MacApplicationProcess {
            start: 1235,
            ..process
        };
        assert!(select_macos_app_process(std::slice::from_ref(&application), restarted).is_err());
        assert!(select_macos_app_process(&[application.clone(), application], process).is_err());
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchOperation {
    operation_id: String,
    parameter: Option<Value>,
}
#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    ExportRelationExperience,
    ImportRelationExperience {
        memory: Value,
    },
    Observe,
    ObserveDocument,
    ObserveTuiText {
        width: u16,
        height: u16,
    },
    /// Local TUI navigation only; GUI activation still uses Execute.
    TuiNavigate {
        observation_id: u64,
        action: String,
        entry_ref: Option<String>,
        query: Option<String>,
        context: Option<String>,
        #[serde(default)]
        exact: bool,
        #[serde(default = "default_steps")]
        max_steps: u16,
        #[serde(default = "default_width")]
        width: u16,
        #[serde(default = "default_height")]
        height: u16,
    },
    ExecuteBatchV1 {
        observation_id: u64,
        operations: Vec<BatchOperation>,
        #[serde(default = "default_width")]
        width: u16,
        #[serde(default = "default_height")]
        height: u16,
    },
    Execute {
        observation_id: u64,
        operation_id: String,
        parameter: Option<Value>,
    },
    Quit,
}
fn default_steps() -> u16 {
    64
}
fn default_width() -> u16 {
    120
}
fn default_height() -> u16 {
    40
}
fn main() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();
    select_at_process_start(cli.session).map_err(io::Error::other)?;
    gui2tui::backend::set_external_text_limit(cli.max_edit_bytes);
    tokio::runtime::Runtime::new()?.block_on(run(cli))
}
async fn run(cli: Cli) -> Result<(), Box<dyn Error>> {
    let timeout = Duration::from_millis(cli.timeout_ms);
    let backend = if cfg!(windows) || (cfg!(target_os = "macos") && cli.application_id.is_none()) {
        DesktopBackend::connect(timeout).await?
    } else {
        AtspiBackend::connect(timeout)
            .await?
            .with_tree_read_concurrency(usize::from(cli.ax_read_concurrency))
            .into()
    };
    let options = InspectOptions {
        verbose: false,
        max_depth: cli.max_depth,
        max_nodes: cli.max_nodes,
    };
    let applications = backend.applications().await?;
    let selected = if let Some(locator) = cli.application_id.as_ref() {
        applications
            .iter()
            .find(|application| &application.backend_locator == locator)
            .ok_or_else(|| {
                io::Error::other("Exact application is no longer present; no name rebinding")
            })?
    } else if let Some(name) = cli.app.as_deref() {
        DesktopBackend::select_application(&applications, Some(name), None)?
    } else {
        #[cfg(target_os = "macos")]
        {
            let process = cli
                .macos_app_process
                .ok_or_else(|| io::Error::other("Expected an explicit application selection"))?;
            select_macos_app_process(&applications, process)?
        }
        #[cfg(not(target_os = "macos"))]
        return Err(io::Error::other("Expected an explicit application selection").into());
    };
    let mut app = TuiApplication::new_selected(
        backend,
        selected.clone(),
        options,
        Duration::from_millis(500),
        BootstrapStrategy::Walk,
        2048,
        PresentationMode::Transcompiled,
        cli.spatial_tui,
        (120, 40),
        false,
    )
    .await?;
    app.configure_decision_annotations(cli.decision_annotations);
    if let Some(path) = &cli.relation_store {
        app.configure_relation_store(path, cli.relation_context.as_deref().unwrap())
            .map_err(io::Error::other)?;
    }
    let mut observation: Option<AgentObservation> = None;
    let mut serial = 0u64;
    let mut stdout = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let request = serde_json::from_str::<Request>(&line?);
        let response = match request {
            Ok(Request::Quit) => break,
            Ok(
                request @ (Request::Observe
                | Request::ObserveDocument
                | Request::ObserveTuiText { .. }),
            ) => {
                observation = None;
                serial += 1;
                let view_size = match &request {
                    Request::ObserveTuiText { width, height } => Some((*width, *height)),
                    _ => None,
                };
                let fresh = match request {
                    Request::ObserveTuiText { .. } if !cli.spatial_tui => {
                        Err("Experimental TUI text requires --spatial-tui".into())
                    }
                    Request::ObserveDocument | Request::ObserveTuiText { .. } => {
                        app.agent_observe_document(serial).await
                    }
                    _ => app.agent_observe(serial).await,
                };
                match fresh {
                    Ok(fresh) => {
                        let data = fresh.data.clone();
                        match view_size
                            .map(|(width, height)| app.agent_render_tui_text(&fresh, width, height))
                            .transpose()
                        {
                            Ok(view) => {
                                observation = Some(fresh);
                                if let Some(view) = view {
                                    json!({"ok":true,"observation":data,"tui_view":view})
                                } else {
                                    json!({"ok":true,"observation":data})
                                }
                            }
                            Err(error) => {
                                json!({"ok":false,"error":error,"delivery":"not_attempted"})
                            }
                        }
                    }
                    Err(error) => json!({"ok": false, "error": error, "delivery": "not_attempted"}),
                }
            }
            Ok(Request::ExportRelationExperience) => {
                if observation.is_none() {
                    json!({"ok":false,"error":"Observe before exporting experience","delivery":"not_attempted"})
                } else {
                    json!({"ok":true,"memory":app.agent_export_experience()})
                }
            }
            Ok(Request::ImportRelationExperience { memory }) => {
                if observation.is_none() {
                    json!({"ok":false,"error":"Observe before importing read-only experience","delivery":"not_attempted"})
                } else {
                    match app.agent_import_experience(memory) {
                        Ok(()) => json!({"ok":true,"execution_authority":false}),
                        Err(error) => json!({"ok":false,"error":error,"delivery":"not_attempted"}),
                    }
                }
            }
            Ok(Request::TuiNavigate {
                observation_id,
                action,
                entry_ref,
                query,
                context,
                exact,
                max_steps,
                width,
                height,
            }) => {
                let prior = observation
                    .take()
                    .filter(|o| o.data["observation_id"] == observation_id);
                if prior.is_none() || !cli.spatial_tui {
                    json!({"ok":false,"delivery":"not_attempted",
                        "error":"Local TUI navigation requires --spatial-tui and a current unconsumed observation"})
                } else {
                    // Query navigation is re-evaluated on a fresh observation;
                    // no old object locator is silently rebound or activated.
                    let selection = match entry_ref.as_deref() {
                        Some(reference) if action == "enter_group" => app
                            .agent_capture_directory_selection(prior.as_ref().unwrap(), reference)
                            .map(Some),
                        Some(_) => {
                            Err("Directory references are only valid for enter_group".into())
                        }
                        None => Ok(None),
                    };
                    match selection {
                        Err(error) => json!({"ok":false,"error":error,"delivery":"not_attempted"}),
                        Ok(selection) => {
                            serial += 1;
                            match app.agent_observe_document(serial).await {
                                Ok(fresh) => match app
                                    .agent_tui_navigate(
                                        &fresh,
                                        &action,
                                        selection.as_ref(),
                                        query.as_deref(),
                                        context.as_deref(),
                                        exact,
                                        max_steps,
                                        width,
                                        height,
                                    )
                                    .await
                                {
                                    Ok(mut result) => {
                                        let data = fresh.data.clone();
                                        observation = Some(fresh);
                                        result["navigation"]["requested_observation_id"] =
                                            json!(observation_id);
                                        json!({"ok":true,"observation":data,
                                    "tui_view":result["tui_view"].take(),"navigation":result["navigation"].take()})
                                    }
                                    Err(error) => {
                                        json!({"ok":false,"error":error,"delivery":"not_attempted"})
                                    }
                                },
                                Err(error) => {
                                    json!({"ok":false,"error":error,"delivery":"not_attempted"})
                                }
                            }
                        }
                    }
                }
            }
            Ok(Request::ExecuteBatchV1 {
                observation_id,
                operations,
                width,
                height,
            }) => {
                let prior = observation
                    .take()
                    .filter(|o| o.data["observation_id"] == observation_id);
                if !cli.spatial_tui || prior.is_none() {
                    json!({"ok":false,"delivery":"not_attempted",
                        "error":"Batch requires --spatial-tui and a current unconsumed observation"})
                } else {
                    let requests = operations
                        .into_iter()
                        .map(|operation| (operation.operation_id, operation.parameter))
                        .collect();
                    match app
                        .agent_execute_batch_v1(
                            prior.unwrap(),
                            requests,
                            &mut serial,
                            width,
                            height,
                        )
                        .await
                    {
                        Ok((mut response, fresh)) => {
                            observation = fresh;
                            response["ok"] = json!(true);
                            response
                        }
                        Err(error) => json!({"ok":false,"delivery":"not_attempted","error":error}),
                    }
                }
            }
            Ok(Request::Execute {
                observation_id,
                operation_id,
                parameter,
            }) => {
                match observation
                    .take()
                    .filter(|o| o.data["observation_id"] == observation_id)
                {
                    None => {
                        json!({"ok": false, "error": "Observe first; missing or consumed observation", "delivery": "not_attempted"})
                    }
                    Some(observed) => {
                        if cli.spatial_tui {
                            app.agent_tui_prepare_execution();
                        }
                        match app.agent_execute(observed, &operation_id, parameter).await {
                            Ok(receipt) => json!({"ok": true, "receipt": receipt}),
                            // An error can follow a backend call. Never interpret it as permission to retry.
                            Err(error) => {
                                json!({"ok": false, "error": error.to_string(), "delivery": error.delivery()})
                            }
                        }
                    }
                }
            }
            Err(error) => {
                json!({"ok": false, "error": error.to_string(), "delivery": "not_attempted"})
            }
        };
        let encoding_started = std::time::Instant::now();
        let encoded = serde_json::to_string(&response)?;
        let encoding_ms = encoding_started.elapsed().as_secs_f64() * 1000.0;
        let write_started = std::time::Instant::now();
        writeln!(stdout, "{encoded}")?;
        stdout.flush()?;
        if response["observation"]["version"]
            == gui2tui::transcompile::document::wire::DOCUMENT_VERSION
        {
            eprintln!(
                "{}",
                json!({"stage":"agent_jsonl_transport","observation_id":serial,"bytes":encoded.len(),
                "utf8_encoding_ms":encoding_ms,"write_flush_ms":write_started.elapsed().as_secs_f64()*1000.0})
            );
        }
    }
    app.shutdown().await;
    Ok(())
}
