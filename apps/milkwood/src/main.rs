mod app;
mod cloud;
mod planner;
mod reading;
mod show;
mod theme;
mod widgets;

use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "milkwood",
    version,
    about = "Open-source audio mixer for radio, podcasts and audio drama"
)]
struct Cli {
    /// Show file to open (created on first save if it does not exist).
    #[arg(long, default_value = "milkwood-show.json")]
    show: String,
    /// Audio files to load into the players: the first into Player A, the
    /// second into Player B.
    #[arg(long = "play", value_name = "FILE")]
    play: Vec<std::path::PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// List audio devices and their fingerprints, then exit.
    Devices,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Devices) => list_devices(),
        None => run_ui(cli.show, cli.play),
    }
}

fn run_ui(show_path: String, files: Vec<std::path::PathBuf>) -> Result<()> {
    // The window's icon, where the system takes one from the window: the
    // task bar on Windows and Linux, the Dock on macOS when the mixer runs
    // outside its bundle.
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"))
        .map_err(|e| anyhow!("the built-in icon does not load: {e}"))?;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Milkwood")
            .with_icon(icon)
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Milkwood",
        options,
        Box::new(move |cc| Ok(Box::new(app::MilkwoodApp::new(cc, show_path, files)))),
    )
    .map_err(|e| anyhow!("could not start the UI: {e}"))
}

fn list_devices() -> Result<()> {
    let devices = milkwood_devices::enumerate()?;
    if devices.is_empty() {
        println!("No audio devices found.");
        return Ok(());
    }
    let keys: Vec<_> = devices.iter().map(|d| d.key.clone()).collect();
    let ids = milkwood_devices::resolve(&keys);
    for (d, id) in devices.iter().zip(ids) {
        let rate = d
            .default_sample_rate
            .map(|r| format!("{r} Hz"))
            .unwrap_or_else(|| "-".into());
        println!(
            "{:<40} in {:>2}  out {:>2}  {:>9}  [{}]  {:?}",
            d.name, d.inputs, d.outputs, rate, d.host, id
        );
    }
    Ok(())
}
