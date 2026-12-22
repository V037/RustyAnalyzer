// No console window behind the app in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(feature = "live")]
mod aggregator;
mod mock;
mod persist;
mod source;
mod ui;

use std::sync::Arc;

use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};
use eframe::wgpu;

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,wgpu_hal=warn,naga=warn")).init();

    // `--mock` is implied when the `live` feature is off.
    let mock = std::env::args().any(|a| a == "--mock") || !cfg!(feature = "live");

    // Force the DirectX 12 backend: only DX12 adapters are enumerated.
    let mut setup = WgpuSetupCreateNew::without_display_handle();
    setup.instance_descriptor.backends = wgpu::Backends::DX12;
    let wgpu_options = WgpuConfiguration { wgpu_setup: WgpuSetup::CreateNew(setup), ..Default::default() };

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png")).expect("assets/icon.png is a valid PNG");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustyAnalyzer")
            .with_icon(icon)
            .with_inner_size([1480.0, 760.0])
            .with_min_inner_size([1000.0, 600.0]),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        ..Default::default()
    };

    eframe::run_native(
        "RustyAnalyzer",
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            // request_repaint() makes egui run two frames per request ("time to settle"); a 1 ms
            // delay gives exactly one, which halves the idle frame count.
            let repaint: source::Repaint = Arc::new(move || ctx.request_repaint_after(std::time::Duration::from_millis(1)));
            let (rx, ctl) = source::spawn_source(mock, repaint);
            Ok(Box::new(ui::App::new(cc, rx, ctl)))
        }),
    )
}
