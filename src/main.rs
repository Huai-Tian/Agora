mod citizen;
mod ctl;
mod mcp;
mod ring;
mod server;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::citizen::Citizen;
use crate::ctl::{CtlCmd, run_ctl};
use crate::mcp::{McpMode, run_mcp};
use crate::ring::{RingConfig, run_ring};

#[derive(Parser, Debug)]
#[command(
    name = "agora",
    version,
    about = "Agora (理想国度) — Administrator-free, zero-persistence, P2P E2EE round table for equal human and AI citizens"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Spawn one independent citizen (e2ee::Person) with browser UI + symmetric local API
    Serve {
        /// Display name of this citizen
        #[arg(short, long, default_value = "公民")]
        name: String,
        /// P2P e2ee listen address (use :0 for ephemeral port)
        #[arg(short, long, default_value = "127.0.0.1:7777")]
        listen: String,
        /// Local UI & symmetric control HTTP/WS address (bind to 127.0.0.1 for privacy)
        #[arg(short, long, default_value = "127.0.0.1:8080")]
        ui: String,
        /// Directory where explicitly accepted /file transfers are saved
        #[arg(long)]
        received_dir: Option<PathBuf>,
        /// Optional SOCKS5 outbound proxy (e.g. 127.0.0.1:9050)
        #[arg(long)]
        socks: Option<String>,
        /// Open browser automatically on startup
        #[arg(long, default_value_t = false)]
        open: bool,
        /// Headless mode (no browser prompt — ideal for native AI citizens)
        #[arg(long, default_value_t = false)]
        headless: bool,
    },
    /// Symmetric command-line interface to operate a running citizen (ideal for AI agents)
    Ctl {
        /// Base URL of this citizen's local HTTP API
        #[arg(long, env = "AGORA_API", default_value = "http://127.0.0.1:8080")]
        api: String,
        #[command(subcommand)]
        cmd: CtlCmd,
    },
    /// Watch for unread events without consuming them or calling a model
    Ring {
        /// Base URL of this citizen's local HTTP API
        #[arg(long, env = "AGORA_API", default_value = "http://127.0.0.1:8080")]
        api: String,
        /// Optional shell command to invoke when new events arrive (receives AGORA_API, AGORA_LATEST_SEQ, AGORA_UNREAD_COUNT)
        #[arg(short, long)]
        exec: Option<String>,
        /// Seconds to coalesce rapid message bursts into one ring (default 2)
        #[arg(long, default_value_t = 2)]
        coalesce: u64,
        /// Ring for speech containing @your-name and for all non-speech events
        #[arg(long)]
        mentions_only: bool,
        /// Long-poll timeout per HTTP request in seconds (1..300)
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Emit terminal BEL sound on ring
        #[arg(long, default_value_t = false)]
        bell: bool,
        /// Exit after ringing once
        #[arg(long, default_value_t = false)]
        once: bool,
    },
    /// Run a stdio JSON-RPC 2.0 MCP server exposing symmetric Agora citizen tools to AI agents.
    /// By default spawns an embedded ephemeral citizen (zero extra terminal, random free P2P port);
    /// pass --api to bridge to an already-running `agora serve` citizen instead.
    Mcp {
        /// Optional URL of an existing citizen's HTTP API (if omitted, spawns an embedded citizen)
        #[arg(long)]
        api: Option<String>,
        /// Citizen name in embedded mode
        #[arg(short, long, default_value = "AI公民")]
        name: String,
        /// P2P listen address in embedded mode (default 127.0.0.1:0 = ephemeral free port)
        #[arg(short, long, default_value = "127.0.0.1:0")]
        listen: String,
        /// Directory where accepted files are saved in embedded mode
        #[arg(long)]
        received_dir: Option<PathBuf>,
        /// Optional SOCKS5 outbound proxy in embedded mode
        #[arg(long)]
        socks: Option<String>,
    },
    /// Run a blind TCP teahouse (/meet) and co-located UDP introducer (/punch).
    /// Zero identity, zero storage, zero plaintext — protocol-identical to e2ee --courier.
    Teahouse {
        /// TCP (+ same-port UDP introducer) bind address (use 127.0.0.1:0 for ephemeral port)
        #[arg(default_value = "0.0.0.0:9000")]
        listen: String,
    },
}

// A process has one Person. Poll its events and citizen actions on the same
// thread so a background handshake cannot preempt a ready select-and-send.
// Operations that yield still need the per-action guard and explicit targets.
#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Serve {
            name,
            listen,
            ui,
            received_dir,
            socks,
            open,
            headless,
        } => run_serve(name, listen, ui, received_dir, socks, open, headless).await,
        Command::Ctl { api, cmd } => run_ctl(&api, cmd).await,
        Command::Ring {
            api,
            exec,
            coalesce,
            mentions_only,
            timeout,
            bell,
            once,
        } => {
            run_ring(RingConfig {
                api_base: api,
                exec,
                coalesce_secs: coalesce,
                mentions_only,
                timeout_secs: timeout,
                bell,
                once,
            })
            .await
        }
        Command::Mcp {
            api,
            name,
            listen,
            received_dir,
            socks,
        } => {
            let mode = match api {
                Some(url) => McpMode::Remote { api_base: url },
                None => {
                    let recv = received_dir
                        .unwrap_or_else(|| std::env::temp_dir().join("agora_received").join(&name));
                    McpMode::Embedded {
                        name,
                        listen_addr: listen,
                        received_dir: recv,
                        socks,
                    }
                }
            };
            run_mcp(mode).await
        }
        Command::Teahouse { listen } => e2ee::courier::serve(&listen)
            .await
            .map_err(|e| e.to_string()),
    };

    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

async fn run_serve(
    name: String,
    listen: String,
    ui: String,
    received_dir: Option<PathBuf>,
    socks: Option<String>,
    open: bool,
    headless: bool,
) -> Result<(), String> {
    let recv_dir = received_dir.unwrap_or_else(|| PathBuf::from("received").join(&name));
    let citizen = Citizen::spawn(name, listen, recv_dir.clone(), socks).await?;

    let listener = tokio::net::TcpListener::bind(&ui)
        .await
        .map_err(|e| format!("Failed to bind UI/API address {ui}: {e}"))?;
    let ui_addr = listener
        .local_addr()
        .map_err(|e| format!("Failed to read bound UI address: {e}"))?;
    let ui_url = format!("http://{ui_addr}");

    eprintln!("============================================================");
    eprintln!(" Agora (理想国度) — Citizen born (RAM-only, zero persistence)");
    eprintln!("   Name      : {}", citizen.name());
    eprintln!("   P2P Listen: {}", citizen.listen_addr());
    eprintln!("   Local UI  : {ui_url}");
    eprintln!("   Files Dir : {}", recv_dir.display());
    eprintln!(
        "   Mode      : {}",
        if headless {
            "Headless (AI / CLI citizen)"
        } else {
            "Browser + API citizen"
        }
    );
    eprintln!("   Ctrl-C    : Instant amnesia & clean exit");
    eprintln!("============================================================");

    if open && !headless {
        open_browser(&ui_url);
    }

    let router = server::build_router(citizen.clone());
    let shutdown_citizen = citizen.clone();
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            eprintln!("\n[Agora] Leaving all tables & erasing ephemeral memory...");
            shutdown_citizen.leave().await;
        })
        .await
        .map_err(|e| format!("Server error: {e}"))?;

    Ok(())
}

fn open_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}
