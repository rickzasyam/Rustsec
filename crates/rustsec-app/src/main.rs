#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bench;
mod diag;
mod engine;
mod gui;
mod updater;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "rustsec",
    about = "Rustsec: Unified Ultra-Light Remote Gaming & Desktop App (Zero-VPN P2P)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Run RTX 3070 NVENC, DXGI Desktop Duplication, ViGEmBus, and STUN NAT diagnostics
    Diag,
    /// Run a live end-to-end DXGI -> Compress -> AEAD -> Adaptive FEC -> UDP P2P benchmark
    Bench {
        /// Number of live frames to benchmark
        #[arg(long, default_value_t = 30)]
        frames: u32,
        /// Simulate WAN packet loss percentage (e.g., 5.0 for 5% 4G/5G loss recovery test)
        #[arg(long, default_value_t = 5.0)]
        sim_loss: f32,
    },
    /// Run headless Host mode (LAN auto-discovery + optional Signaling WAN P2P)
    Host {
        #[arg(long, default_value = "PC-Rumah-RTX3070")]
        name: String,
        #[arg(long, default_value_t = 47960)]
        port: u16,
        #[arg(long, default_value = "rustsec-dev-token")]
        secret: String,
        #[arg(long)]
        signaling: Option<String>,
    },
    /// Connect directly to a Host over LAN or P2P WAN from CLI (diagnostic stream test)
    Connect {
        #[arg(long)]
        addr: String,
        #[arg(long, default_value = "rustsec-dev-token")]
        secret: String,
    },
}

fn main() -> Result<()> {
    // Attach parent console ONLY when invoked with CLI subcommands (diag/bench/host/connect)
    // so double-clicking rustsec.exe opens cleanly with ZERO ugly black CMD window!
    #[cfg(windows)]
    if std::env::args().len() > 1 {
        unsafe {
            let _ = windows::Win32::System::Console::AttachConsole(
                windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }
    }
    updater::cleanup_old_binary();
    // Upgrade Windows timer resolution from 15.6ms -> 1.0ms (Parsec/Moonlight standard!)
    rustsec_capture::enable_high_res_timer();
    // Safety net: ensure Windows system cursors & native display resolution are always restored on startup
    rustsec_capture::input::restore_system_cursors();
    rustsec_capture::display::restore_default_display_mode();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "rustsec_app=info,rustsec_net=info".into()),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Some(Commands::Diag) => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(diag::run_diagnostics())?;
        }
        Some(Commands::Bench { frames, sim_loss }) => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(bench::run_pipeline_benchmark(frames, sim_loss))?;
        }
        Some(Commands::Host {
            name,
            port,
            secret,
            signaling,
        }) => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(engine::run_headless_host(name, port, secret, signaling))?;
        }
        Some(Commands::Connect { addr, secret }) => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(engine::run_headless_client_test(addr, secret))?;
        }
        None => {
            gui::launch_gui()?;
        }
    }

    Ok(())
}
