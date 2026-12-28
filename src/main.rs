use std::{
    io::{self, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Result;
use clap::{Parser, ValueEnum};
use kuldur::{
    agent::run_agent, config::Config, events::Event, factory::build_sandbox, model::{ChatClient, client_for},
};
use serde_json::Value;

const DIM: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";
const YELLOW: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Role {
    Agent,
    Coder,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Coder => "coder",
        }
    }
}

#[derive(Debug, Parser)]
#[command(name = "kuldur", about = "Local tool-using AI agent")]
struct Args {
    #[arg(help = "Task to run; omit for interactive chat")]
    task: Vec<String>,
    #[arg(
        long,
        help = "Auto-approve asks for this session; hard denials and tainted turns still require a human"
    )]
    yes: bool,
    #[arg(long, help = "Check for missing models and offer to download them")]
    setup: bool,
    #[arg(long, help = "Print effective permissions and exit")]
    permissions: bool,
    #[arg(long, value_enum, default_value_t = Role::Agent)]
    role: Role,
    #[arg(long, help = "Serve the local M2 web interface")]
    serve: bool,
    #[arg(
        long,
        default_value = "127.0.0.1:8765",
        help = "Web bind address; non-loopback requires --allow-lan and KULDUR_AUTH_TOKEN"
    )]
    bind: String,
    #[arg(
        long,
        help = "Explicitly permit a non-loopback bind; requires KULDUR_AUTH_TOKEN"
    )]
    allow_lan: bool,
    #[arg(long, requires = "serve", help = "Open the workbench in its own app window; closing the window quits")]
    open: bool,
    #[arg(long, hide = true)]
    finish_update: Option<PathBuf>,
    #[arg(long, hide = true, requires = "finish_update")]
    wait_pid: Option<u32>,
    #[arg(long, hide = true, requires = "finish_update")]
    restart_file: Option<PathBuf>,
}

struct Console {
    in_text: bool,
}

impl Console {
    fn emit(&mut self, event: Event) {
        match event {
            Event::ChatToken { text } => {
                self.in_text = true;
                print!("{text}");
                let _ = io::stdout().flush();
            }
            event => {
                if self.in_text {
                    println!();
                    self.in_text = false;
                }
                match event {
                    Event::ToolCall { name, arguments } => {
                        println!("{YELLOW}> {name}({}){RESET}", arguments)
                    }
                    Event::TerminalOutput { text } => print!("{DIM}  | {text}{RESET}"),
                    Event::CodeEdit { diff, .. } => print!("{DIM}{diff}{RESET}"),
                    Event::ToolResult { name, text } if name != "run_command" => {
                        let first = text.lines().next().unwrap_or("");
                        let color = if text.starts_with("ERROR") { RED } else { DIM };
                        println!(
                            "{color}  = {}{RESET}",
                            first.chars().take(160).collect::<String>()
                        );
                    }
                    Event::Error { message } => eprintln!("{RED}error: {message}{RESET}"),
                    Event::StepLimit { .. } => eprintln!("{RED}step limit reached{RESET}"),
                    _ => {}
                }
            }
        }
    }
}

fn confirm(command: &str, reason: &str, human_required: bool) -> bool {
    println!("{YELLOW}! needs your approval: {reason}\n  {command}{RESET}");
    if human_required {
        println!("  human approval is required; auto-approve cannot answer this request");
    }
    print!("  allow? [y/N] ");
    let _ = io::stdout().flush();
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).is_ok()
        && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

async fn turn(
    text: &str,
    config: &Config,
    sandbox: &kuldur::sandbox::Sandbox,
    client: &dyn ChatClient,
    history: &mut Vec<Value>,
    role: Role,
) {
    let cancelled = Arc::new(AtomicBool::new(false));
    let signal = cancelled.clone();
    let watcher = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.store(true, Ordering::Relaxed);
        }
    });
    let mut console = Console { in_text: false };
    let mut emit = |event| console.emit(event);
    let mut ask = confirm;
    let _ = run_agent(
        text,
        &mut emit,
        config,
        sandbox,
        client,
        history,
        Some(&mut ask),
        Some(&cancelled),
        role.as_str(),
    )
    .await;
    watcher.abort();
}

fn main() -> Result<()> {
    kuldur::init_tls();
    // Opened by a double click on Kuldur.app: macOS passes no arguments. The app
    // starts this program directly, because macOS ties the permissions for desktop
    // control to the program an app starts, and a script in between breaks that.
    let args = if std::env::args_os().len() == 1 && kuldur::mac_bundle().is_some() {
        Args::parse_from(["kuldur", "--serve", "--open"])
    } else {
        Args::parse()
    };
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    // macOS draws windows on the main thread only, so the server runs beside it.
    #[cfg(target_os = "macos")]
    if args.serve && args.open {
        let mut address: std::net::SocketAddr = args.bind.parse()?;
        if address.ip().is_unspecified() {
            address.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
        }
        let config = Config::load(None)?;
        return kuldur::mac_window::run(runtime, address, move || async move {
            kuldur::server::serve(config, &args.bind, args.allow_lan).await
        });
    }
    runtime.block_on(run(args))
}

async fn run(args: Args) -> Result<()> {
    if let Some(target) = &args.finish_update {
        return kuldur::updater::finish_update(
            target,
            args.wait_pid.unwrap_or_default(),
            args.restart_file
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("restart file is required"))?,
        );
    }
    let config = Config::load(None)?;
    if args.setup {
        return kuldur::setup::run_cli(std::sync::Arc::new(config), kuldur::runtime_root()).await;
    }
    if args.serve {
        if args.open {
            let bind = args.bind.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(650)).await;
                let host = bind
                    .replace("0.0.0.0", "127.0.0.1")
                    .replace("[::]", "[::1]");
                let url = format!("http://{host}");
                // Desktop style: its own window. Fall back to the default browser.
                if !kuldur::browser::open_app_window(&url) {
                    #[cfg(windows)]
                    let _ = std::process::Command::new("cmd")
                        .args(["/C", "start", "", &url])
                        .spawn();
                    #[cfg(all(unix, not(target_os = "macos")))]
                    let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
                    return;
                }
                // Closing the window quits Kuldur, like any desktop program.
                let mut seen = false;
                let mut gone_for = 0u32;
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    if kuldur::server::ui_connections() > 0 {
                        seen = true;
                        gone_for = 0;
                    } else if seen {
                        gone_for += 1;
                        if gone_for >= 10 {
                            kuldur::browser::shutdown().await;
                            std::process::exit(0);
                        }
                    }
                }
            });
        }
        return kuldur::server::serve(config, &args.bind, args.allow_lan).await;
    }
    let mut sandbox = build_sandbox(&config)?;
    if args.yes {
        sandbox.permissions.auto_approve = true;
    }
    if args.permissions {
        println!("{}", sandbox.permissions.summary());
        return Ok(());
    }
    let client = client_for(&config)?;
    let mut history = Vec::new();
    println!(
        "{DIM}model: {}  workspace: {}",
        match args.role {
            Role::Coder => &config.coder_model,
            Role::Agent => &config.agent_model,
        },
        config.workspace_dir.display()
    );
    println!(
        "auto-approve: {}  audit log: logs/audit-*.jsonl{RESET}",
        if sandbox.permissions.auto_approve {
            "ON"
        } else {
            "off"
        }
    );
    if !args.task.is_empty() {
        turn(
            &args.task.join(" "),
            &config,
            &sandbox,
            client.as_ref(),
            &mut history,
            args.role,
        )
        .await;
        return Ok(());
    }
    println!("Interactive mode. Empty line or Ctrl-D to quit.");
    loop {
        print!("\nyou> ");
        io::stdout().flush()?;
        let mut text = String::new();
        if io::stdin().read_line(&mut text)? == 0 || text.trim().is_empty() {
            break;
        }
        turn(
            text.trim(),
            &config,
            &sandbox,
            client.as_ref(),
            &mut history,
            args.role,
        )
        .await;
    }
    Ok(())
}
