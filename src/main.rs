#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod export;
mod gpu;
mod ipc;
mod loader;
mod scan;
mod state;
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

    // Start decoding the first comparison now, while the window and the GPU
    // are being set up, instead of after.
    let predecode = loader::Predecode::start(first_comparison(&args), ctx_slot.clone());

    warm_up_dx12();
    let mut wgpu_options = egui_wgpu::WgpuConfiguration {
        surface: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        ..Default::default()
    };
    if let Some(existing) = vulkan_setup() {
        wgpu_options.wgpu_setup = existing;
    } else if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
        setup.device_descriptor = Arc::new(device_descriptor);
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
        // The app saves the window placement itself (see `state::Placement`);
        // eframe restores it.
        persist_window: false,
        persistence_path: state::settings_file(),
        ..Default::default()
    };
    let relaunch_app = relaunch.clone();
    let result = eframe::run_native(
        "img-ab",
        options,
        Box::new(move |cc| {
            let _ = ctx_slot.set(cc.egui_ctx.clone());
            Ok(Box::new(app::App::new(cc, args, rx, relaunch_app, predecode)))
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

/// The files of the first comparison the paths open, if any.
fn first_comparison(args: &[PathBuf]) -> Vec<PathBuf> {
    if args.is_empty() {
        return Vec::new();
    }
    scan::add_paths(&scan::Session::from_files(Vec::new()), args.to_vec(), app::saved_matching())
        .and_then(|s| s.comparisons.first().map(|c| c.items.iter().flatten().map(|i| i.path.clone()).collect()))
        .unwrap_or_default()
}

/// Ask for the adapter's full texture size so large upscales fit.
fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    let base = if adapter.get_info().backend == wgpu::Backend::Gl {
        wgpu::Limits::downlevel_webgl2_defaults()
    } else {
        wgpu::Limits::default()
    };
    wgpu::DeviceDescriptor {
        label: Some("img-ab device"),
        required_limits: wgpu::Limits { max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d, ..base },
        ..Default::default()
    }
}

/// Set up the GPU through Vulkan alone. Letting wgpu look at every API also
/// asks DirectX 12 about every adapter, which takes about 300 ms with a few
/// of them (an integrated GPU, virtual displays), and Vulkan is what it picks
/// anyway where it works. None (and the usual search) without a Vulkan GPU,
/// or when WGPU_BACKEND chooses the API.
fn vulkan_setup() -> Option<egui_wgpu::WgpuSetup> {
    if !cfg!(windows) || std::env::var_os("WGPU_BACKEND").is_some() {
        return None;
    }
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        flags: wgpu::InstanceFlags::from_build_config().with_env(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance),
        ..Default::default()
    }))
    .ok()?;
    if adapter.get_info().device_type == wgpu::DeviceType::Cpu {
        return None;
    }
    let (device, queue) = block_on(adapter.request_device(&device_descriptor(&adapter))).ok()?;
    Some(egui_wgpu::WgpuSetup::Existing(egui_wgpu::WgpuSetupExisting { instance, adapter, device, queue }))
}

/// Start up DirectX 12 on another thread while the window and Vulkan are set
/// up. Presenting to a window goes through DXGI even with Vulkan, and its
/// first use costs about 300 ms that would otherwise come after the window
/// opens; run alongside, it brings the first image about 200 ms sooner.
fn warm_up_dx12() {
    if cfg!(windows) {
        std::thread::spawn(|| {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::DX12,
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            });
            let _ = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()));
        });
    }
}

/// wgpu's native futures are ready when first polled.
fn block_on<F: std::future::Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}
