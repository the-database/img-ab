#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod export;
mod gpu;
mod ipc;
mod loader;
mod scan;
mod update;
mod watch;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use eframe::{egui, egui_wgpu, wgpu};

fn main() -> eframe::Result {
    let mut raw: Vec<_> = std::env::args_os().skip(1).collect();
    // Started by a self-update: the old version may still be closing, so don't
    // hand the paths to it, and wait for it to let go of the single-instance pipe.
    let updated = raw.first().is_some_and(|a| a == UPDATED_FLAG);
    if updated {
        raw.remove(0);
    }
    let args: Vec<PathBuf> = raw.into_iter().map(PathBuf::from).map(|p| std::path::absolute(&p).unwrap_or(p)).collect();

    if !updated && ipc::forward(&args) {
        return Ok(());
    }
    let (tx, rx) = crossbeam_channel::unbounded();
    let ctx_slot = Arc::new(OnceLock::new());
    ipc::listen(tx, ctx_slot.clone(), updated);
    let relaunch: app::Relaunch = Arc::new(Mutex::new(None));

    let mut wgpu_options = egui_wgpu::WgpuConfiguration {
        surface: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        ..Default::default()
    };
    if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
        // Ask for the adapter's full texture size so large upscales fit.
        setup.device_descriptor = Arc::new(|adapter| {
            let base = if adapter.get_info().backend == wgpu::Backend::Gl {
                wgpu::Limits::downlevel_webgl2_defaults()
            } else {
                wgpu::Limits::default()
            };
            wgpu::DeviceDescriptor {
                label: Some("img-ab device"),
                required_limits: wgpu::Limits {
                    max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d,
                    ..base
                },
                ..Default::default()
            }
        });
    }

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo.png")).ok();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("img-ab")
        .with_inner_size([1280.0, 800.0])
        .with_maximized(true)
        .with_drag_and_drop(true);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        persist_window: false,
        ..Default::default()
    };
    let relaunch_app = relaunch.clone();
    let result = eframe::run_native(
        "img-ab",
        options,
        Box::new(move |cc| {
            let _ = ctx_slot.set(cc.egui_ctx.clone());
            Ok(Box::new(app::App::new(cc, args, rx, relaunch_app)))
        }),
    );
    // The window has closed and settings are saved: start the new version.
    if let Some(paths) = relaunch.lock().unwrap().take()
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = std::process::Command::new(exe).arg(UPDATED_FLAG).args(paths).spawn();
    }
    result
}

const UPDATED_FLAG: &str = "--updated";
