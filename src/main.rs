#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod brand;

use anyhow::{Context, Result, bail};
use eframe::egui;
use std::ffi::OsString;
#[cfg(all(windows, not(debug_assertions)))]
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use thiscord::app_runtime::AppRuntime;
use thiscord::audio::AudioEngine;
use thiscord::ui::ThisCordApp;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const HELP: &str = "ThisCord 2.0 - private peer-to-peer chat and voice\n\nUSAGE:\n    ThisCord.exe [OPTIONS]\n\nOPTIONS:\n    --data-dir <PATH>    Store this identity and profile in PATH\n    --bind-port <PORT>   Override the local UDP listener port (default: 7462)\n    --audio-check        Open default audio muted and deafened for one second\n    --smoke-test         Open a real window with isolated data, then exit after two seconds\n    -h, --help           Show this help\n    -V, --version        Show the version";

#[derive(Default)]
struct Cli {
    data_dir: Option<PathBuf>,
    bind_port: Option<u16>,
    audio_check: bool,
    smoke_test: bool,
    help: bool,
    version: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            print_cli(&format!("ThisCord could not start: {error:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let cli = parse_cli(std::env::args_os().skip(1))?;
    if cli.help {
        print_cli(HELP);
        return Ok(());
    }
    if cli.version {
        print_cli(&format!("ThisCord {VERSION}"));
        return Ok(());
    }
    if cli.audio_check {
        return audio_check();
    }

    let smoke_dir = cli.smoke_test.then(smoke_data_dir).transpose()?;
    let data_dir = cli
        .data_dir
        .clone()
        .or_else(|| smoke_dir.clone())
        .map_or_else(default_data_dir, Ok)?;
    let exit_after = cli.smoke_test.then_some(Duration::from_secs(2));
    let bind_port = cli.bind_port;
    let startup_failed = Arc::new(AtomicBool::new(false));
    let startup_failed_for_app = startup_failed.clone();
    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("ThisCord {VERSION}"))
            .with_icon(egui::IconData {
                rgba: brand::icon_pixels(64),
                width: 64,
                height: 64,
            })
            .with_inner_size([1_280.0, 760.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };

    let result = eframe::run_native(
        "ThisCord",
        native_options,
        Box::new(move |cc| {
            let app: Box<dyn eframe::App> = match AppRuntime::start_with_bind_port(
                data_dir.clone(),
                cc.egui_ctx.clone(),
                bind_port,
            ) {
                Ok(runtime) => Box::new(ThisCordApp::new_with_exit_after(cc, runtime, exit_after)),
                Err(error) => {
                    startup_failed_for_app.store(true, Ordering::Release);
                    Box::new(StartupErrorApp::new(format!("{error:#}"), exit_after))
                }
            };
            Ok(app)
        }),
    );
    if let Some(path) = smoke_dir
        && path.starts_with(std::env::temp_dir())
    {
        let _ = std::fs::remove_dir_all(path);
    }
    result.map_err(|error| anyhow::anyhow!(error.to_string()))?;
    if cli.smoke_test && startup_failed.load(Ordering::Acquire) {
        bail!("smoke-test profile startup failed")
    }
    Ok(())
}

fn parse_cli(args: impl IntoIterator<Item = OsString>) -> Result<Cli> {
    let mut cli = Cli::default();
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        match argument.to_string_lossy().as_ref() {
            "-h" | "--help" => cli.help = true,
            "-V" | "--version" => cli.version = true,
            "--audio-check" => cli.audio_check = true,
            "--smoke-test" => cli.smoke_test = true,
            "--data-dir" => {
                let value = args.next().context("--data-dir requires a path")?;
                if value.is_empty() {
                    bail!("--data-dir requires a non-empty path");
                }
                cli.data_dir = Some(PathBuf::from(value));
            }
            "--bind-port" => {
                let value = args.next().context("--bind-port requires a UDP port")?;
                let value = value.to_string_lossy();
                cli.bind_port = Some(
                    value
                        .parse::<u16>()
                        .ok()
                        .filter(|port| *port != 0)
                        .context("--bind-port must be between 1 and 65535")?,
                );
            }
            unknown => bail!("unknown option {unknown:?}; use --help"),
        }
    }
    if cli.audio_check && cli.smoke_test {
        bail!("--audio-check and --smoke-test cannot be used together");
    }
    Ok(cli)
}

fn default_data_dir() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .context("Windows local application data directory is unavailable; pass --data-dir")?;
    Ok(PathBuf::from(base).join("ThisCord"))
}

fn smoke_data_dir() -> Result<PathBuf> {
    let path = std::env::temp_dir().join(format!(
        "thiscord-smoke-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&path)
        .with_context(|| format!("create smoke-test directory {}", path.display()))?;
    Ok(path)
}

fn audio_check() -> Result<()> {
    let mut engine = AudioEngine::start().context("open default audio devices")?;
    engine.set_muted(true);
    engine.set_deafened(true);
    std::thread::sleep(Duration::from_secs(1));
    let status = engine.status();
    let output_error = status.output_error.clone();
    print_cli(&format!(
        "audio-check: output={} ({}) microphone={} ({}) state=muted,deafened duration=1s output_error={} microphone_error={}",
        if status.output_available {
            "available"
        } else {
            "unavailable"
        },
        status.output_name.as_deref().unwrap_or("unnamed"),
        if status.capture_available {
            "available"
        } else {
            "listen-only"
        },
        status.capture_name.as_deref().unwrap_or("none"),
        output_error.as_deref().unwrap_or("none"),
        status.capture_error.as_deref().unwrap_or("none"),
    ));
    engine.stop();
    if !status.output_available || output_error.is_some() {
        bail!("audio output did not remain available for the full check")
    }
    Ok(())
}

struct StartupErrorApp {
    message: String,
    exit_at: Option<Instant>,
}

impl StartupErrorApp {
    fn new(message: String, exit_after: Option<Duration>) -> Self {
        Self {
            message,
            exit_at: exit_after.map(|duration| Instant::now() + duration),
        }
    }
}

impl eframe::App for StartupErrorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(exit_at) = self.exit_at {
            if Instant::now() >= exit_at {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            ctx.request_repaint_after(exit_at.saturating_duration_since(Instant::now()));
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.28).max(40.0));
                ui.heading("ThisCord could not open this profile");
                ui.add_space(12.0);
                ui.label(&self.message);
                ui.add_space(18.0);
                if ui.button("Close").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }
}

#[cfg(all(windows, not(debug_assertions)))]
fn print_cli(message: &str) {
    if writeln!(std::io::stdout().lock(), "{message}").is_ok() {
        return;
    }
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
    if let Ok(mut output) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
        let _ = writeln!(output, "{message}");
    }
}

#[cfg(not(all(windows, not(debug_assertions))))]
fn print_cli(message: &str) {
    println!("{message}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_isolated_instance_options() {
        let cli =
            parse_cli(["--data-dir", "test-profile", "--bind-port", "8462"].map(OsString::from))
                .unwrap();
        assert_eq!(cli.data_dir, Some(PathBuf::from("test-profile")));
        assert_eq!(cli.bind_port, Some(8462));
    }

    #[test]
    fn rejects_conflicting_diagnostics() {
        assert!(parse_cli(["--audio-check", "--smoke-test"].map(OsString::from)).is_err());
    }

    #[test]
    fn rejects_zero_bind_port() {
        assert!(parse_cli(["--bind-port", "0"].map(OsString::from)).is_err());
    }
}
