#[cfg(unix)]
use std::process::Command as ProcessCommand;
use std::{
    error::Error,
    io::{self, IsTerminal, Write},
    path::Path,
    process::ExitCode,
    time::Duration,
};

use clap::{Parser, Subcommand, ValueEnum};
#[cfg(unix)]
use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::{
    cursor::{Hide, Show},
    event::{DisableMouseCapture, EnableMouseCapture, Event, EventStream},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use futures_lite::StreamExt;
use gui2tui::{
    backend::{ApplicationRef, BootstrapStrategy, DesktopBackend, InspectOptions},
    product::headless::{SessionChoice, SessionSelection, SessionTopology},
    runtime::signals::{RuntimeSignal, RuntimeSignals},
    transcompile::PresentationMode,
    tui::{
        app::TuiApplication,
        external_text::HandlerOutcome,
        input::mouse_to_intent,
        selector::{
            ApplicationSelector, RunningApplication, SelectorIntent, SelectorTarget,
            key_to_selector_intent, mouse_click,
        },
    },
};
use ratatui::{Terminal, backend::CrosstermBackend};
use tracing_subscriber::EnvFilter;

#[derive(Clone)]
struct SelectedApplication {
    backend: DesktopBackend,
    application: ApplicationRef,
}

struct SelectorSnapshot {
    backend: DesktopBackend,
    applications: Vec<ApplicationRef>,
}

enum InitialApplication {
    Named(String),
    Enumerated(SelectedApplication),
}

#[derive(Debug, Parser)]
#[command(
    name = "gui2tui",
    version,
    about = "Interact with a GUI application through a terminal-native semantic UI"
)]
struct Cli {
    /// Opt-in private relation archive, shared with Human/Agent. No automatic exploration.
    #[arg(long, requires = "relation_context")]
    relation_store: Option<std::path::PathBuf>,
    /// Explicit environment/version namespace; change it when requalifying history.
    #[arg(long, requires = "relation_store")]
    relation_context: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,

    /// Open an accessible application by its exact name or unambiguous substring.
    #[arg(value_name = "APP", conflicts_with = "app")]
    application: Option<String>,
    /// Debug-build-only terminal restoration failpoint used by the lifecycle harness.
    #[cfg(debug_assertions)]
    #[arg(long, hide = true)]
    test_panic_after_attach: bool,

    /// Accessible application name or an unambiguous substring.
    #[arg(long, value_name = "NAME", global = true)]
    app: Option<String>,

    /// Connection environment. Omit to reuse a valid managed descriptor, otherwise use desktop.
    #[arg(long, value_enum, value_name = "SESSION", global = true)]
    session: Option<SessionChoice>,

    /// Maximum accessibility-tree depth per snapshot.
    #[arg(long, default_value_t = 64)]
    max_depth: usize,

    /// Maximum accessibility objects per snapshot.
    #[arg(long, default_value_t = 10_000)]
    max_nodes: usize,
    /// Optional shared research annotations in public actions; default off.
    #[arg(long, value_enum, default_value = "off")]
    decision_annotations: gui2tui::transcompile::document::annotations::AnnotationMode,

    /// Maximum bytes exported for whole-text editing; increase for larger documents.
    #[arg(long, default_value_t = 256 * 1024, value_parser = parse_edit_limit)]
    max_edit_bytes: usize,

    /// Per-operation D-Bus/AT-SPI timeout in milliseconds.
    #[arg(long, hide = true)]
    timeout_ms: Option<u64>,

    /// Maximum wait for a related AT-SPI event before fallback refresh.
    #[arg(long, default_value_t = 500, hide = true, value_parser = clap::value_parser!(u64).range(1..))]
    settle_ms: u64,

    /// Initial semantic bootstrap strategy.
    #[arg(long, value_enum, default_value_t = BootstrapStrategy::Auto, hide = true)]
    bootstrap: BootstrapStrategy,

    /// Maximum buffered AT-SPI events before a correctness resync.
    #[arg(long, hide = true)]
    event_buffer_capacity: Option<usize>,

    /// Frontend projection pipeline; legacy preserves the Phase 3B flat mapping.
    #[arg(long, value_enum, default_value_t = PresentationMode::Transcompiled, hide = true)]
    presentation: PresentationMode,

    /// Terminal-native spatial reconstruction and responsive composition (v0.2).
    #[arg(long, value_enum, default_value_t = LayoutMode::Spatial)]
    layout: LayoutMode,

    /// Private local modality broker socket; absent means safe read-only fallback.
    #[arg(long, global = true)]
    modality_socket: Option<std::path::PathBuf>,
    /// Endpoint is on another host: only explicit file bytes may be handed off.
    #[arg(long)]
    modality_remote: bool,

    /// Disable terminal mouse capture (keyboard remains available).
    #[arg(long, global = true)]
    no_mouse: bool,

    /// Optional workflow-center executable opened by F7; no shell command parsing.
    #[arg(long, global = true, default_value = "jev-anything-console")]
    workflow_client: std::path::PathBuf,

    /// Write contents-free product lifecycle diagnostics to a private runtime log.
    #[arg(long, value_enum, default_value_t = LogLevel::Off, global = true)]
    log_level: LogLevel,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum LayoutMode {
    /// Keep the compatibility linear scene renderer.
    Flat,
    /// Render the SpatialEvidence/TuiLayoutPlan composition (the v0.2 default).
    Spatial,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open the application selector (also the default with no command).
    Run,
    /// Check installation, terminal and selected-session access without reading GUI contents.
    Doctor {
        #[arg(long)]
        verbose: bool,
        #[arg(long)]
        json: bool,
        /// Save a contents-free JSON report to a new private file (never overwrite).
        #[arg(long, value_name = "FILE")]
        report: Option<std::path::PathBuf>,
    },
    /// Inspect or explicitly initialize the optional XDG configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Manage explicit GUI launchers stored in the user configuration.
    App {
        #[command(subcommand)]
        command: AppCommand,
    },
    /// Start a registered GUI application, wait for AT-SPI, and open it.
    Launch {
        /// Registered launcher id from `gui2tui app list`.
        id: String,
    },
    /// Configure a managed headless accessibility session.
    Setup {
        #[command(subcommand)]
        command: SetupCommand,
    },
    /// Run the low-level semantic inspector through the unified CLI.
    Inspect {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Manage the optional same-host modality endpoint.
    Endpoint {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}
#[derive(Debug, Subcommand)]
enum SetupCommand {
    /// Start (or reuse) a persistent session available to future terminals.
    Persistent {
        #[arg(long, default_value = "1440x900x24")]
        screen: String,
    },
    /// Open a shell or run one command in an isolated session that ends on exit.
    Temporary {
        #[arg(last = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Report whether the persistent managed session is running.
    Status,
    /// Stop the persistent managed session and disable automatic attachment.
    Stop,
    /// Restart the persistent managed session.
    Restart {
        #[arg(long, default_value = "1440x900x24")]
        screen: String,
    },
}
#[derive(Debug, Subcommand)]
enum ConfigCommand {
    Path,
    Check,
    Show,
    Init,
}
#[derive(Debug, Subcommand)]
enum AppCommand {
    /// Add a launcher without invoking a shell.
    Add {
        /// Executable name/path. Omit it to use the interactive setup wizard.
        program: Option<String>,
        /// Short launcher id shown in the selector; defaults to executable name.
        #[arg(long)]
        id: Option<String>,
        /// Expected AT-SPI application name; defaults to ID.
        #[arg(long = "match", value_name = "AT_SPI_NAME")]
        match_name: Option<String>,
        /// Maximum time to wait for AT-SPI registration.
        #[arg(long, default_value_t = 15_000, value_parser = clap::value_parser!(u64).range(100..=120_000))]
        wait_ms: u64,
        /// Replace an existing launcher with the same id.
        #[arg(long)]
        replace: bool,
        /// Arguments passed directly to the program. Put them after `--`.
        #[arg(last = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// List registered launchers and their direct argv (no shell).
    List,
    /// Remove a registered launcher.
    Remove { id: String },
}
#[derive(Clone, Copy, Debug, ValueEnum)]
enum LogLevel {
    Off,
    Info,
    Debug,
}

fn parse_edit_limit(value: &str) -> Result<usize, String> {
    value
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=i32::MAX as usize).contains(n))
        .ok_or_else(|| "expected a byte limit between 1 and 2147483647".into())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let setup_command = matches!(&cli.command, Some(Command::Setup { .. }));
    let session = if setup_command {
        None
    } else {
        match gui2tui::product::headless::select_at_process_start(cli.session) {
            Ok(selection) => {
                if !matches!(
                    &cli.command,
                    Some(Command::Doctor { .. })
                        | Some(Command::Config { .. })
                        | Some(Command::App { .. })
                        | Some(Command::Inspect { .. })
                        | Some(Command::Endpoint { .. })
                ) {
                    eprintln!("Session: {}", selection.summary());
                    if let Some(diagnostic) = selection.diagnostic.as_deref() {
                        eprintln!("warning: {diagnostic}");
                    }
                }
                Some(selection)
            }
            Err(error) => {
                eprintln!("error: session selection failed: {error}");
                return ExitCode::FAILURE;
            }
        }
    };
    #[cfg(windows)]
    {
        // The shared interactive futures need more stack than the Windows
        // executable's default main thread provides in development builds.
        let terminal = std::thread::Builder::new()
            .name("gui2tui-terminal".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || run_cli(cli, session));
        match terminal {
            Ok(thread) => match thread.join() {
                Ok(code) => code,
                Err(_) => ExitCode::FAILURE,
            },
            Err(error) => {
                eprintln!("error: cannot start terminal runtime: {error}");
                ExitCode::FAILURE
            }
        }
    }
    #[cfg(not(windows))]
    run_cli(cli, session)
}

fn run_cli(cli: Cli, session: Option<SessionSelection>) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: cannot start async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(dispatch(cli, session)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(mut cli: Cli, session: Option<SessionSelection>) -> Result<(), Box<dyn Error>> {
    use gui2tui::product::{
        config::{Config, LauncherConfig},
        doctor, launcher, paths,
    };
    let mut launch_id = None;
    let direct_application = cli.application.take();
    match cli.command.take() {
        Some(Command::Setup { command }) => {
            return run_setup(command);
        }
        Some(Command::Inspect { args }) => {
            return run_inspector(
                args,
                session
                    .as_ref()
                    .ok_or("Session selection missing for inspector")?
                    .topology,
            );
        }
        Some(Command::Endpoint { args }) => {
            return run_companion("gui2tui-local", args);
        }
        Some(Command::Doctor {
            verbose,
            json,
            report,
        }) => {
            let result = doctor::run(
                cli.modality_socket.as_deref(),
                session
                    .as_ref()
                    .ok_or("Session selection missing for diagnostics")?,
            )
            .await;
            if let Some(path) = report {
                result.write_private(&path)?;
                eprintln!(
                    "Contents-free report saved; GUI text, input, queries, payloads and URIs excluded."
                );
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&result)?);
            } else {
                print!("{}", result.text(verbose));
            }
            if !result.healthy() {
                return Err("Diagnostics found a blocking issue; see FAIL guidance above".into());
            }
            return Ok(());
        }
        Some(Command::Config { command }) => {
            let path = paths::config_path()?;
            match command {
                ConfigCommand::Path => println!("{}", path.display()),
                ConfigCommand::Init => {
                    Config::init(&path)?;
                    println!("Created {}", path.display());
                }
                ConfigCommand::Check => {
                    Config::load(&path)?;
                    println!("PASS: {} (defaults when absent)", path.display());
                }
                ConfigCommand::Show => {
                    let mut config = Config::load(&path)?;
                    config.apply_overrides(
                        cli.timeout_ms,
                        cli.event_buffer_capacity,
                        cli.no_mouse,
                    )?;
                    print!("{}", toml::to_string_pretty(&config)?);
                }
            }
            return Ok(());
        }
        Some(Command::App { command }) => {
            if cfg!(windows) && matches!(&command, AppCommand::Add { .. }) {
                return Err("Saved launchers are unavailable on Windows. Open the application in the current desktop and select it in GUI2TUI.".into());
            }
            let path = paths::config_path()?;
            let mut config = Config::load(&path)?;
            match command {
                AppCommand::Add {
                    program,
                    id,
                    match_name,
                    wait_ms,
                    replace,
                    args,
                } => {
                    let (id, launcher) = complete_launcher_fields(program, id, match_name, args)?;
                    gui2tui::product::launcher::validate_program(&launcher.program)?;
                    if config.launchers.contains_key(&id) && !replace {
                        return Err(format!(
                            "launcher '{id}' already exists; pass --replace to update it"
                        )
                        .into());
                    }
                    config.launchers.insert(
                        id.clone(),
                        LauncherConfig {
                            wait_ms,
                            ..launcher
                        },
                    );
                    config.save(&path)?;
                    println!("Registered launcher '{id}' in {}", path.display());
                    println!(
                        "The real AT-SPI application name will be discovered and saved on the first successful launch."
                    );
                    if let Err(warning) = launcher::validate_launch_environment(
                        &config.launchers.get(&id).unwrap().program,
                    ) {
                        eprintln!("warning: {warning}");
                    }
                    println!("Run it with: gui2tui launch {id}");
                }
                AppCommand::List => {
                    if config.launchers.is_empty() {
                        println!("No launchers registered. Add one with `gui2tui app add`.");
                    }
                    for (id, entry) in &config.launchers {
                        println!(
                            "{id}\tstatus={}\tprogram={}\tmatch={}\targs={}",
                            if entry.verified {
                                "verified"
                            } else {
                                "unverified"
                            },
                            entry.program,
                            entry.match_name,
                            entry.args.len()
                        );
                    }
                }
                AppCommand::Remove { id } => {
                    if config.launchers.remove(&id).is_none() {
                        return Err(format!("launcher '{id}' is not registered").into());
                    }
                    config.save(&path)?;
                    println!("Removed launcher '{id}'");
                }
            }
            return Ok(());
        }
        Some(Command::Launch { id }) => launch_id = Some(id),
        Some(Command::Run) | None => {}
    }
    if let Some(application) = direct_application {
        if cli.app.is_some() {
            return Err("use either APP or --app NAME, not both".into());
        }
        cli.app = Some(application);
    }
    let session = session.ok_or("Session selection missing for interactive runtime")?;
    let mut config = Config::load(&paths::config_path()?)?;
    config.apply_overrides(cli.timeout_ms, cli.event_buffer_capacity, cli.no_mouse)?;
    if let Some(id) = launch_id {
        let registered =
            config.launchers.get(&id).cloned().ok_or_else(|| {
                format!("launcher '{id}' is not registered; run `gui2tui app list`")
            })?;
        eprintln!(
            "Starting launcher '{id}' and waiting up to {} ms for AT-SPI registration...",
            registered.wait_ms
        );
        let outcome = launcher::ensure_running(
            &id,
            &registered,
            Duration::from_millis(config.runtime.backend_timeout_ms),
        )
        .await?;
        if let Some(entry) = config.launchers.get_mut(&id) {
            entry.verified = true;
            if outcome.discovered_name {
                entry.match_name = outcome.application_name.clone();
            }
            config.save(&paths::config_path()?)?;
        }
        if outcome.discovered_name {
            eprintln!(
                "Discovered and saved AT-SPI application name '{}'.",
                outcome.application_name
            );
        }
        cli.app = Some(outcome.application_name);
    }
    if !matches!(cli.log_level, LogLevel::Off) {
        let path = paths::runtime_dir()?.join("product.log");
        let file = open_product_log(&path)?;
        file.set_len(0)?;
        // General AT-SPI tracing may include payloads. Deliberately allow only
        // this contents-free product target, never arbitrary RUST_LOG filters.
        let filter = match cli.log_level {
            LogLevel::Debug => "off,gui2tui::product=debug",
            _ => "off,gui2tui::product=info",
        };
        let _ = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_env_filter(EnvFilter::new(filter))
            .with_writer(file)
            .try_init();
    }
    tracing::info!(target: "gui2tui::product", version=env!("CARGO_PKG_VERSION"), "session starting");
    let result = run(cli, config, session).await;
    tracing::info!(target: "gui2tui::product", success=result.is_ok(), "session stopped");
    result
}

#[cfg(unix)]
fn open_product_log(path: &Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(io::Error::other("Unsafe diagnostic log path"));
    }
    Ok(file)
}

#[cfg(windows)]
fn open_product_log(path: &Path) -> io::Result<std::fs::File> {
    use gui2tui::runtime::windows_files::{create_private_file, open_private_file};
    match open_private_file(path, true) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => create_private_file(path),
        existing => existing,
    }
}

#[cfg(unix)]
fn companion_path(name: &str) -> Result<std::path::PathBuf, Box<dyn Error>> {
    Ok(gui2tui::product::paths::companion(name)?.path)
}

#[cfg(unix)]
fn run_companion(name: &str, args: Vec<String>) -> Result<(), Box<dyn Error>> {
    // Preserve process ownership: signals must reach the endpoint/inspector,
    // rather than terminating a waiting wrapper and orphaning its child.
    use std::os::unix::process::CommandExt;
    Err(ProcessCommand::new(companion_path(name)?)
        .args(args)
        .exec()
        .into())
}

#[cfg(windows)]
fn run_companion(_: &str, _: Vec<String>) -> Result<(), Box<dyn Error>> {
    Err("This companion is unavailable on Windows. Use `gui2tui --session desktop`.".into())
}

fn run_inspector(mut args: Vec<String>, topology: SessionTopology) -> Result<(), Box<dyn Error>> {
    let mut selected = vec![
        "--session".to_owned(),
        match topology {
            SessionTopology::CurrentDesktop => "desktop".to_owned(),
            SessionTopology::ManagedHeadless => "managed".to_owned(),
        },
    ];
    selected.append(&mut args);
    run_companion("gui2tui-inspect", selected)
}

#[cfg(unix)]
fn run_setup(command: SetupCommand) -> Result<(), Box<dyn Error>> {
    let helper = companion_path("headless-session")?;
    let current = std::env::current_exe()?;
    let mut args = Vec::new();
    let run_doctor = match command {
        SetupCommand::Persistent { screen } => {
            args.extend(["persistent-start".to_owned(), "--screen".to_owned(), screen]);
            true
        }
        SetupCommand::Temporary { command } => {
            args.push("temporary".to_owned());
            if !command.is_empty() {
                args.push("--".to_owned());
                args.extend(command);
            }
            false
        }
        SetupCommand::Status => {
            args.push("status".to_owned());
            false
        }
        SetupCommand::Stop => {
            args.push("stop".to_owned());
            false
        }
        SetupCommand::Restart { screen } => {
            args.extend(["restart".to_owned(), "--screen".to_owned(), screen]);
            true
        }
    };
    let status = ProcessCommand::new(helper)
        .env("GUI2TUI_SETUP_BINARY", &current)
        .args(args)
        .status()?;
    if !status.success() {
        return Err(format!("headless environment setup exited with {status}").into());
    }
    if run_doctor {
        println!("\nVerifying the managed session with a fresh GUI2TUI process...");
        let status = ProcessCommand::new(current)
            .args(["--session", "managed", "doctor"])
            .status()?;
        if !status.success() {
            return Err("Managed session started, but diagnostics did not pass".into());
        }
    }
    Ok(())
}

#[cfg(windows)]
fn run_setup(_: SetupCommand) -> Result<(), Box<dyn Error>> {
    Err("Managed Headless sessions require Linux. Use `gui2tui --session desktop`.".into())
}

fn complete_launcher_fields(
    program: Option<String>,
    id: Option<String>,
    match_name: Option<String>,
    mut args: Vec<String>,
) -> Result<(String, gui2tui::product::config::LauncherConfig), Box<dyn Error>> {
    let interactive = program.is_none();
    if interactive && !io::stdin().is_terminal() {
        return Err(
            "Executable is required when stdin is not a terminal; try `gui2tui app add PROGRAM`"
                .into(),
        );
    }
    let program = match program {
        Some(program) => program,
        None => prompt_required("Executable")?,
    };
    let inferred_id = Path::new(&program)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(program.as_str())
        .to_owned();
    let id = id.unwrap_or(inferred_id);
    let match_name = match_name.unwrap_or_else(|| id.clone());
    if interactive && args.is_empty() {
        loop {
            let argument = prompt("Extra argument (blank to finish)")?;
            if argument.is_empty() {
                break;
            }
            args.push(argument);
        }
    }
    Ok((
        id,
        gui2tui::product::config::LauncherConfig {
            program,
            args,
            match_name,
            ..Default::default()
        },
    ))
}

fn prompt(label: &str) -> io::Result<String> {
    print!("{label}: ");
    io::stdout().flush()?;
    let mut value = String::new();
    io::stdin().read_line(&mut value)?;
    Ok(value.trim().to_owned())
}

fn prompt_required(label: &str) -> Result<String, Box<dyn Error>> {
    let value = prompt(label)?;
    if value.is_empty() {
        return Err(format!("{label} cannot be empty").into());
    }
    Ok(value)
}

async fn run(
    cli: Cli,
    mut config: gui2tui::product::config::Config,
    session: SessionSelection,
) -> Result<(), Box<dyn Error>> {
    let timeout = Duration::from_millis(config.runtime.backend_timeout_ms);
    let recovered = gui2tui::runtime::artifacts::recover_abandoned()?;
    tracing::debug!(
        recovered_artifact_namespaces = recovered,
        "runtime startup recovery"
    );
    let mut signals = RuntimeSignals::new()?;
    let mut guard = TerminalGuard::attach(config.terminal.mouse)?;
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous_hook(info);
    }));
    let stdout = io::stdout();
    let terminal_backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(terminal_backend)?;
    let mut terminal_events = EventStream::new();

    #[cfg(debug_assertions)]
    if cli.test_panic_after_attach {
        panic!("controlled Phase 4A terminal restoration failpoint");
    }

    let initial_application = match cli.app {
        Some(name) => InitialApplication::Named(name),
        None => {
            let Some(application) = run_selector(
                &mut terminal,
                &mut signals,
                &mut terminal_events,
                &mut guard,
                timeout,
                config.terminal.mouse,
                &mut config,
                &session,
                None,
            )
            .await?
            else {
                return Ok(());
            };
            InitialApplication::Enumerated(application)
        }
    };

    terminal.draw(|frame| frame.render_widget(ratatui::widgets::Paragraph::new("Loading the application's accessible interface... Large applications may take a few seconds."), frame.area()))?;
    let initial_terminal = terminal.size()?;
    gui2tui::backend::set_external_text_limit(cli.max_edit_bytes);
    let inspect_options = InspectOptions {
        verbose: false,
        max_depth: cli.max_depth,
        max_nodes: cli.max_nodes,
    };
    let initial_size = (initial_terminal.width, initial_terminal.height);
    let mut app = match initial_application {
        InitialApplication::Named(name) => {
            let backend = DesktopBackend::connect(timeout).await?;
            TuiApplication::new(
                backend,
                name,
                inspect_options,
                Duration::from_millis(cli.settle_ms),
                cli.bootstrap,
                config.runtime.event_queue_capacity,
                cli.presentation,
                matches!(cli.layout, LayoutMode::Spatial),
                initial_size,
                config.interaction.complex_text.is_some(),
            )
            .await?
        }
        InitialApplication::Enumerated(selected) => {
            TuiApplication::new_selected(
                selected.backend,
                selected.application,
                inspect_options,
                Duration::from_millis(cli.settle_ms),
                cli.bootstrap,
                config.runtime.event_queue_capacity,
                cli.presentation,
                matches!(cli.layout, LayoutMode::Spatial),
                initial_size,
                config.interaction.complex_text.is_some(),
            )
            .await?
        }
    };

    app.configure_decision_annotations(cli.decision_annotations);
    if let Some(path) = &cli.relation_store {
        app.configure_relation_store(path, cli.relation_context.as_deref().unwrap())
            .map_err(io::Error::other)?;
    }
    app.configure_modality_client(cli.modality_socket.or(config.resources.socket.clone()));
    app.configure_modality_remote(cli.modality_remote || config.resources.remote);

    // Keep one Crossterm reader during normal attached operation. The complex
    // text path explicitly retires it before giving the real terminal to the
    // configured handler, then creates exactly one replacement on return.
    let mut input_available = true;
    let mut pending_terminal_event: Option<io::Result<Event>> = None;
    let mut liveness =
        tokio::time::interval(gui2tui::runtime::RuntimeLimits::default().lifecycle_probe);
    liveness.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut content_tick = tokio::time::interval(Duration::from_millis(25));
    content_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut redraw = true;
    'runtime: loop {
        if redraw && guard.attached {
            terminal.draw(|frame| app.render(frame))?;
        }
        redraw = false;
        tokio::select! {
            signal = signals.recv() => {
                match signal {
                    RuntimeSignal::Stop => {
                        tracing::debug!(target: "gui2tui::product", "terminal stop signal received");
                        break;
                    }
                    RuntimeSignal::Detach => {
                        guard.detach();
                        app.set_terminal_attached(false);
                    }
                    RuntimeSignal::Reattach => {
                        tracing::debug!("reattachment signal received");
                        if !guard.attached {
                            app.begin_terminal_reattach();
                            guard = TerminalGuard::attach(config.terminal.mouse)?;
                            tracing::debug!("terminal modes restored for reattachment");
                            drop(terminal_events);
                            terminal_events = EventStream::new();
                            input_available = true;
                            // Terminal::clear queries remote cursor position
                            // (DSR), which may block on a PTY without replies.
                            // Fullscreen resize invalidates buffers without DSR.
                            let (width, height) = crossterm::terminal::size()?;
                            terminal.resize(ratatui::layout::Rect::new(0, 0, width, height))?;
                            tracing::debug!("terminal frame invalidated for reattachment");
                            app.set_terminal_attached(true);
                            redraw = true;
                        }
                    }
                    RuntimeSignal::Suspend => {
                        // Retire the reader before constructing its replacement:
                        // EventStream::new acquires the shared reader lock, which
                        // the old stream's pending poll can hold until Drop wakes it.
                        drop(terminal_events);
                        guard.detach();
                        app.set_terminal_attached(false);
                        gui2tui::runtime::signals::suspend_current_process()?;
                        app.begin_terminal_reattach();
                        guard = TerminalGuard::attach(config.terminal.mouse)?;
                        terminal_events = EventStream::new();
                        input_available = true;
                        let (width, height) = crossterm::terminal::size()?;
                        terminal.resize(ratatui::layout::Rect::new(0, 0, width, height))?;
                        app.set_terminal_attached(true);
                        // Repaint the last authoritative scene immediately;
                        // the following fresh read then converges any GUI
                        // changes that happened while this process was stopped.
                        terminal.draw(|frame| app.render(frame))?;
                        app.refresh_after_terminal_resume().await;
                        redraw = true;
                    }
                    RuntimeSignal::Resume => {
                        // SIGCONT already resumes the synchronous SIGSTOP
                        // transition. Reacquisition occurs before that call
                        // returns, so a queued notification needs no action.
                    }
                }
            },
            terminal_event = async {
                if guard.attached && input_available {
                    if let Some(event) = pending_terminal_event.take() {
                        Some(event)
                    } else {
                        terminal_events.next().await
                    }
                } else {
                    std::future::pending().await
                }
            } => {
                let Some(terminal_event) = terminal_event else {
                    input_available = false;
                    guard.detach();
                    app.set_terminal_attached(false);
                    continue;
                };
                redraw = true;
                match terminal_event? {
                    Event::Key(key) => {
                        if key.code == crossterm::event::KeyCode::Char('c')
                            && key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL) {
                            tracing::debug!(target: "gui2tui::product", "terminal interrupt key received");
                        }
                        if key.code == crossterm::event::KeyCode::F(7)
                            && key.kind != crossterm::event::KeyEventKind::Release
                            && app.accepts_application_selector_shortcut() {
                            let Some(application) = app.workflow_application_locator() else {
                                app.set_shell_status("Workflow center unavailable while application work is pending");
                                continue;
                            };
                            let application_args = if application.as_atspi().is_some() {
                                ["--application-id".into(), application.encode()]
                            } else if let Some(process) = application.as_macos_ax() {
                                [
                                    "--macos-app-process".into(),
                                    format!("{}:{}", process.process_id, process.process_start),
                                ]
                            } else {
                                app.set_shell_status("Workflow center is unavailable for this desktop backend.");
                                continue;
                            };
                            let bridge = std::env::current_exe()?.with_file_name("gui2tui-agent");
                            // Retire Crossterm before the optional client owns the
                            // terminal. No parent GUI operations run during this wait.
                            drop(terminal_events);
                            guard.detach();
                            app.set_terminal_attached(false);
                            let bridge_options = vec![
                                "--max-nodes".to_owned(), cli.max_nodes.to_string(),
                                "--max-depth".to_owned(), cli.max_depth.to_string(),
                                "--max-edit-bytes".to_owned(), cli.max_edit_bytes.to_string(),
                                "--timeout-ms".to_owned(), config.runtime.backend_timeout_ms.to_string(),
                                "--decision-annotations".to_owned(),
                                cli.decision_annotations.to_possible_value().expect("annotation enum").get_name().to_owned(),
                            ];
                            let (message, shutdown) = run_workflow_center(
                                &cli.workflow_client, &bridge, &application_args, &bridge_options, &mut signals,
                            ).await;
                            if shutdown { break 'runtime; }
                            app.begin_terminal_reattach();
                            terminal_events = EventStream::new();
                            // Drop wakes Crossterm's Mio poller. Prime that wake
                            // while the TTY is still canonical, before a fresh
                            // raw key can share the same readiness batch with it.
                            // Preserve an already queued event rather than discard it.
                            pending_terminal_event = futures_lite::future::poll_once(
                                terminal_events.next(),
                            ).await.flatten();
                            guard = TerminalGuard::attach(config.terminal.mouse)?;
                            input_available = true;
                            let (width, height) = crossterm::terminal::size()?;
                            terminal.resize(ratatui::layout::Rect::new(0, 0, width, height))?;
                            app.set_terminal_attached(true);
                            app.refresh_after_terminal_resume().await;
                            app.set_shell_status(if app.is_available() {
                                message
                            } else {
                                format!("{message} Original application unavailable; b/F5 selects a current application.")
                            });
                            redraw = true;
                            continue;
                        }
                        let selector_requested = app.accepts_application_selector_shortcut()
                            && (key.code == crossterm::event::KeyCode::Char('b')
                                || (!app.is_available()
                                    && app.transport_available()
                                    && key.code == crossterm::event::KeyCode::F(5)));
                        if selector_requested {
                            tracing::debug!(
                                target: "gui2tui::product",
                                current_available = app.is_available(),
                                transport_available = app.transport_available(),
                                "fresh application selection requested"
                            );
                            let selection_transport = app.selection_transport();
                            if let Some(selected) = run_selector(
                                &mut terminal,
                                &mut signals,
                                &mut terminal_events,
                                &mut guard,
                                timeout,
                                config.terminal.mouse,
                                &mut config,
                                &session,
                                selection_transport,
                            )
                            .await?
                            {
                                app.select_fresh_application(
                                    selected.backend,
                                    selected.application,
                                )
                                .await;
                            }
                            tracing::debug!(
                                target: "gui2tui::product",
                                current_available = app.is_available(),
                                "fresh application selector closed"
                            );
                            continue;
                        }
                        if !app.is_available() && key.code == crossterm::event::KeyCode::Char('d') {
                            show_diagnostics(&mut terminal, &mut terminal_events, &session).await?;
                            continue;
                        }
                        if app.prepare_key_feedback(key) && guard.attached {
                            terminal.draw(|frame| app.render(frame))?;
                        }
                        if key.code == crossterm::event::KeyCode::Char('r')
                            && app.accepts_application_selector_shortcut() && app.is_available() {
                            let cancellation = app.begin_refresh_wait();
                            terminal.draw(|frame| app.render(frame))?;
                            let quit = {
                                let operation = app.handle_key_event(key);
                                tokio::pin!(operation);
                                tokio::select! {
                                    quit = &mut operation => quit,
                                    quit = async {
                                        while let Some(event) = terminal_events.next().await {
                                            if let Ok(Event::Key(key)) = event {
                                                if key.code == crossterm::event::KeyCode::Esc { return false; }
                                                if key.code == crossterm::event::KeyCode::Char('c')
                                                    && key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL) { return true; }
                                            }
                                        }
                                        true
                                    } => {
                                        cancellation.cancel();
                                        operation.await || quit
                                    }
                                }
                            };
                            if quit { break; }
                            continue;
                        }
                        if app.handle_key_event(key).await {
                            tracing::debug!(target: "gui2tui::product", "terminal key requested exit");
                            break;
                        }
                    }
                    Event::Mouse(mouse) => {
                        if config.terminal.mouse && let Some(intent) = mouse_to_intent(mouse) {
                            app.handle_mouse(intent).await;
                        }
                    }
                    Event::Resize(_, _) | Event::FocusGained | Event::FocusLost | Event::Paste(_) => {}
                }
            },
            event = app.next_event() => {
                redraw = true;
                if let Some(event) = event {
                    app.apply_external_delivery(event).await;
                } else {
                    app.handle_event_stream_closed().await;
                }
            },
            _ = liveness.tick() => {
                let was_available = app.is_available();
                app.check_application_available().await;
                redraw |= was_available != app.is_available();
            },
            _ = content_tick.tick() => {
                redraw |= app.has_pending_work();
                app.progress_content_operations().await;
            }
        }
        if app.take_external_text_request() {
            let Some(handler) = config.interaction.complex_text.clone() else {
                app.set_shell_status("Edit handler not configured; target remains read-only");
                redraw = true;
                continue;
            };
            let mut session = match app.begin_external_text_interaction().await {
                Ok(session) => session,
                Err(error) => {
                    app.set_shell_status(error);
                    redraw = true;
                    continue;
                }
            };
            app.set_shell_status(format!(
                "Opening configured handler for \"{}\"",
                session.label()
            ));
            if guard.attached {
                terminal.draw(|frame| app.render(frame))?;
            }
            // The handler owns the real terminal. Retire Crossterm's reader so
            // it cannot consume handler input, then recreate it after return.
            drop(terminal_events);
            guard.detach();
            app.set_terminal_attached(false);
            let mut shutdown_requested = false;
            let mut forced_shutdown_during_handler = false;
            let outcome = match session.spawn_handler(&handler) {
                Ok(mut process) => {
                    let child_id = process.id();
                    let mut handler_liveness = tokio::time::interval(
                        gui2tui::runtime::RuntimeLimits::default().lifecycle_probe,
                    );
                    handler_liveness
                        .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tokio::select! {
                            status = process.wait() => break session.finish_handler(status),
                            signal = signals.recv() => match signal {
                                RuntimeSignal::Stop => {
                                    if shutdown_requested {
                                        let candidate_preserved = session
                                            .preserve_while_handler_continues()
                                            .is_some();
                                        tracing::debug!(
                                            child_id,
                                            candidate_preserved,
                                            "repeated shutdown request forced exit while configured handler continues"
                                        );
                                        forced_shutdown_during_handler = true;
                                        break HandlerOutcome::Unchanged;
                                    }
                                    // A foreground editor shares this terminal
                                    // job. Retire all semantic publication
                                    // authority immediately, but keep the
                                    // process alive to reap the editor rather
                                    // than hanging it up and risking user data.
                                    app.shutdown().await;
                                    shutdown_requested = true;
                                    tracing::debug!(
                                        child_id,
                                        "shutdown requested; external text authority retired while awaiting handler exit"
                                    );
                                }
                                RuntimeSignal::Suspend => {
                                    // The handler already owns the terminal;
                                    // stopping GUI2TUI must not reclaim it.
                                    gui2tui::runtime::signals::suspend_current_process()?;
                                }
                                RuntimeSignal::Detach
                                | RuntimeSignal::Reattach
                                | RuntimeSignal::Resume => {}
                            },
                            _ = handler_liveness.tick(), if !shutdown_requested => {
                                app.check_application_available().await;
                            }
                        }
                    }
                }
                Err(outcome) => outcome,
            };
            if forced_shutdown_during_handler {
                break 'runtime;
            }
            if shutdown_requested {
                app.finish_external_text_interaction(session, outcome).await;
                break 'runtime;
            }
            app.begin_terminal_reattach();
            guard = TerminalGuard::attach(config.terminal.mouse)?;
            terminal_events = EventStream::new();
            input_available = true;
            let (width, height) = crossterm::terminal::size()?;
            terminal.resize(ratatui::layout::Rect::new(0, 0, width, height))?;
            app.set_terminal_attached(true);
            app.finish_external_text_interaction(session, outcome).await;
            redraw = true;
        }
    }
    tracing::debug!(target: "gui2tui::product", "interactive input loop ended; retiring application work");
    app.shutdown().await;
    tracing::debug!(target: "gui2tui::product", "interactive application work retired");
    Ok(())
}

async fn run_workflow_center(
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

#[allow(clippy::too_many_arguments)]
async fn run_selector(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    signals: &mut RuntimeSignals,
    events: &mut EventStream,
    guard: &mut TerminalGuard,
    timeout: Duration,
    mouse_enabled: bool,
    config: &mut gui2tui::product::config::Config,
    session: &SessionSelection,
    transport: Option<DesktopBackend>,
) -> Result<Option<SelectedApplication>, io::Error> {
    let launchers = config.launchers.keys().cloned().collect::<Vec<_>>();
    let mut selector = ApplicationSelector::with_launchers(Vec::new(), launchers.clone());
    let mut snapshot = None;
    refresh_selector(&mut selector, &mut snapshot, timeout, &launchers, transport).await;
    tracing::debug!(
        target: "gui2tui::product",
        applications = snapshot
            .as_ref()
            .map_or(0, |current| current.applications.len()),
        "fresh application selector ready"
    );
    loop {
        terminal.draw(|frame| selector.render(frame))?;
        let event = tokio::select! {
            signal = signals.recv() => {
                match signal {
                    RuntimeSignal::Stop => return Ok(None),
                    RuntimeSignal::Detach => guard.detach(),
                    RuntimeSignal::Reattach => {
                        if !guard.attached {
                            *guard = TerminalGuard::attach(mouse_enabled)?;
                            *events = EventStream::new();
                            let (width, height) = crossterm::terminal::size()?;
                            terminal.resize(ratatui::layout::Rect::new(0, 0, width, height))?;
                        }
                    }
                    RuntimeSignal::Suspend => {
                        guard.detach();
                        gui2tui::runtime::signals::suspend_current_process()?;
                        *guard = TerminalGuard::attach(mouse_enabled)?;
                        *events = EventStream::new();
                        let (width, height) = crossterm::terminal::size()?;
                        terminal.resize(ratatui::layout::Rect::new(0, 0, width, height))?;
                        let transport = snapshot.as_ref().map(|current| current.backend.clone());
                        refresh_selector(
                            &mut selector,
                            &mut snapshot,
                            timeout,
                            &launchers,
                            transport,
                        ).await;
                    }
                    RuntimeSignal::Resume => {}
                }
                continue;
            },
            event = async {
                if guard.attached {
                    events.next().await
                } else {
                    std::future::pending().await
                }
            } => match event { Some(event) => event?, None => return Ok(None) },
        };
        match event {
            Event::Key(key) => {
                if selector.filter_key(key) {
                    continue;
                }
                if matches!(
                    key.code,
                    crossterm::event::KeyCode::Char('r') | crossterm::event::KeyCode::F(5)
                ) {
                    let transport = snapshot.as_ref().map(|current| current.backend.clone());
                    refresh_selector(&mut selector, &mut snapshot, timeout, &launchers, transport)
                        .await;
                    continue;
                }
                if key.code == crossterm::event::KeyCode::Char('d') {
                    show_diagnostics(terminal, events, session).await?;
                    continue;
                }
                if let Some(intent) = key_to_selector_intent(key) {
                    if intent == SelectorIntent::Quit {
                        return Ok(None);
                    }
                    if let Some(target) = selector.handle(intent) {
                        if let Some(name) = resolve_selector_target(
                            terminal,
                            events,
                            &mut selector,
                            &mut snapshot,
                            target,
                            config,
                            timeout,
                        )
                        .await?
                        {
                            return Ok(Some(name));
                        }
                    }
                }
            }
            Event::Mouse(mouse) => {
                if mouse_enabled
                    && let Some((x, y)) = mouse_click(mouse)
                    && let Some(target) = selector.click(x, y)
                {
                    if let Some(name) = resolve_selector_target(
                        terminal,
                        events,
                        &mut selector,
                        &mut snapshot,
                        target,
                        config,
                        timeout,
                    )
                    .await?
                    {
                        return Ok(Some(name));
                    }
                }
            }
            Event::Resize(_, _) | Event::FocusGained | Event::FocusLost | Event::Paste(_) => {}
        }
    }
}

async fn resolve_selector_target(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    events: &mut EventStream,
    selector: &mut ApplicationSelector,
    snapshot: &mut Option<SelectorSnapshot>,
    target: SelectorTarget,
    config: &mut gui2tui::product::config::Config,
    timeout: Duration,
) -> io::Result<Option<SelectedApplication>> {
    let SelectorTarget::Launcher(id) = target else {
        let SelectorTarget::Running(application) = target else {
            unreachable!()
        };
        let Some(current) = snapshot.as_ref() else {
            selector.set_message(
                "Application enumeration expired; refresh and choose a current application",
            );
            return Ok(None);
        };
        let Some(exact) = current
            .applications
            .iter()
            .find(|candidate| candidate.backend_locator == application.locator)
            .cloned()
        else {
            selector
                .set_message("Selected application is no longer current; refresh and choose again");
            return Ok(None);
        };
        return Ok(Some(SelectedApplication {
            backend: current.backend.clone(),
            application: exact,
        }));
    };
    terminal.draw(|frame| {
        frame.render_widget(
            ratatui::widgets::Paragraph::new(format!(
                "Starting '{id}' and waiting for its accessible interface..."
            )),
            frame.area(),
        )
    })?;
    let result = match config.launchers.get(&id).cloned() {
        Some(launcher) => wait_for_launcher(terminal, events, &id, &launcher, timeout).await,
        None => Err(format!(
            "launcher '{id}' disappeared from configuration; restart GUI2TUI"
        )),
    };
    match result {
        Ok(outcome) => {
            if let Some(entry) = config.launchers.get_mut(&id) {
                entry.verified = true;
                if outcome.discovered_name {
                    entry.match_name = outcome.application_name.clone();
                }
                let path = gui2tui::product::paths::config_path().map_err(io::Error::other)?;
                if let Err(error) = config.save(&path) {
                    selector.set_message(format!(
                        "Application '{}' started, but launcher verification could not be saved: {error}",
                        outcome.application_name
                    ));
                }
            }
            let launchers = config.launchers.keys().cloned().collect::<Vec<_>>();
            let transport = snapshot.as_ref().map(|current| current.backend.clone());
            refresh_selector(selector, snapshot, timeout, &launchers, transport).await;
            let selected = snapshot.as_ref().and_then(|current| {
                DesktopBackend::select_application(
                    &current.applications,
                    Some(&outcome.application_name),
                    None,
                )
                .ok()
                .cloned()
                .map(|application| SelectedApplication {
                    backend: current.backend.clone(),
                    application,
                })
            });
            if selected.is_none() {
                selector.set_message(format!(
                    "Application '{}' started; choose its exact current entry",
                    outcome.application_name
                ));
            }
            Ok(selected)
        }
        Err(error) => {
            selector.set_message(error);
            Ok(None)
        }
    }
}

async fn wait_for_launcher(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    events: &mut EventStream,
    id: &str,
    launcher: &gui2tui::product::config::LauncherConfig,
    timeout: Duration,
) -> Result<gui2tui::product::launcher::LaunchOutcome, String> {
    let started = tokio::time::Instant::now();
    let mut launch = Box::pin(gui2tui::product::launcher::ensure_running(
        id, launcher, timeout,
    ));
    let mut redraw = tokio::time::interval(Duration::from_millis(100));
    redraw.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            result = &mut launch => return result,
            event = events.next() => {
                match event {
                    Some(Ok(Event::Key(key))) if matches!(key.code, crossterm::event::KeyCode::Esc | crossterm::event::KeyCode::Char('q')) => {
                        return Err(format!("Launch wait for '{id}' cancelled; the program may still be starting"));
                    }
                    Some(Err(error)) => return Err(format!("Terminal input failed while launching: {error}")),
                    None => return Err("Terminal input ended while launching".into()),
                    _ => {}
                }
            }
            _ = redraw.tick() => {
                let elapsed = started.elapsed().as_millis() as u64;
                let remaining = launcher.wait_ms.saturating_sub(elapsed);
                terminal.draw(|frame| {
                    frame.render_widget(
                        ratatui::widgets::Paragraph::new(format!(
                            "Starting '{id}' and waiting for AT-SPI...\n\n{}.{:01}s remaining\n\nEsc/q: cancel wait",
                            remaining / 1000,
                            (remaining % 1000) / 100,
                        )),
                        frame.area(),
                    )
                }).map_err(|error| format!("Cannot redraw launch status: {error}"))?;
            }
        }
    }
}

async fn refresh_selector(
    selector: &mut ApplicationSelector,
    snapshot: &mut Option<SelectorSnapshot>,
    timeout: Duration,
    launchers: &[String],
    transport: Option<DesktopBackend>,
) {
    let result = tokio::time::timeout(timeout, async {
        let backend = match transport {
            Some(backend) => backend,
            None => DesktopBackend::connect(timeout).await?,
        };
        let applications = backend.applications().await?;
        Ok::<_, gui2tui::backend::BackendError>(SelectorSnapshot {
            backend,
            applications,
        })
    })
    .await;
    match result {
        Ok(Ok(current)) => {
            selector.replace(
                current
                    .applications
                    .iter()
                    .map(|application| RunningApplication {
                        index: application.index,
                        name: application.name.clone(),
                        locator: application.backend_locator.clone(),
                    })
                    .collect(),
                launchers.to_vec(),
                None,
            );
            *snapshot = Some(current);
        }
        result => {
            *snapshot = None;
            let status = match result {
                Ok(Err(error)) => error.to_string(),
                _ => {
                    "Accessibility application discovery timed out; press d for diagnostics.".into()
                }
            };
            selector.replace(Vec::new(), launchers.to_vec(), Some(status));
        }
    }
}

async fn show_diagnostics(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    events: &mut EventStream,
    session: &SessionSelection,
) -> io::Result<()> {
    use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
    terminal.draw(|frame| {
        frame.render_widget(
            Paragraph::new("Checking session access (bounded probes)..."),
            frame.area(),
        )
    })?;
    let report = gui2tui::product::doctor::run(None, session).await;
    let text = report.text(false);
    let mut scroll = 0;
    loop {
        terminal.draw(|frame| {
            frame.render_widget(
                Paragraph::new(text.as_str())
                    .wrap(Wrap { trim: true })
                    .scroll((scroll, 0))
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .title("Diagnostics — ↑/↓ scroll | Esc return"),
                    ),
                frame.area(),
            )
        })?;
        match events.next().await {
            Some(Ok(Event::Key(key))) => match key.code {
                crossterm::event::KeyCode::Esc | crossterm::event::KeyCode::Char('q') => {
                    return Ok(());
                }
                crossterm::event::KeyCode::Down => scroll = scroll.saturating_add(1),
                crossterm::event::KeyCode::Up => scroll = scroll.saturating_sub(1),
                _ => {}
            },
            None => return Ok(()),
            Some(Err(error)) => return Err(error),
            _ => {}
        }
    }
}

struct TerminalGuard {
    attached: bool,
}

impl TerminalGuard {
    fn attach(mouse: bool) -> io::Result<Self> {
        enable_raw_mode()?;
        let guard = Self { attached: true };
        execute!(io::stdout(), EnterAlternateScreen, Hide)?;
        // Crossterm's Windows console backend reports this command as unsupported.
        #[cfg(unix)]
        execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                    | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
            )
        )?;
        if mouse {
            execute!(io::stdout(), EnableMouseCapture)?;
        }
        Ok(guard)
    }
    fn detach(&mut self) {
        if self.attached {
            restore_terminal();
            self.attached = false;
        }
    }
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    #[cfg(unix)]
    let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    let _ = execute!(
        io::stdout(),
        Show,
        DisableMouseCapture,
        LeaveAlternateScreen
    );
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.detach();
    }
}
