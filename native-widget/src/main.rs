#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod aura;
mod data_engine;
mod icons;
mod live_engine;
mod renderer;
mod tray;
mod types;
mod updater;
mod win_util;
mod window;

use std::path::PathBuf;
use std::time::Instant;

use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

use crate::data_engine::load_instant_cache_overview;
use crate::live_engine::NativeLiveEngine;
use crate::renderer::{render_verification_screenshots, HitAction, NativeRenderer, RenderInput};
use crate::types::{
    now_epoch_ms, OpenDropdown, OverviewSnapshot, Period, SortMetric, UpdateStatus, PANEL_H,
    PANEL_RADIUS, PANEL_W, PILL_H, PILL_RADIUS, PILL_W,
};
use crate::win_util::{get_process_memory_mb, SingleInstanceGuard};

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let args: Vec<String> = std::env::args().collect();

    // 1. 视觉自动化验收截图模式：--verify-screenshots <dir>
    if let Some(pos) = args.iter().position(|a| a == "--verify-screenshots") {
        let out_dir = args
            .get(pos + 1)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("verify-shots"));
        run_verify_screenshots(&out_dir);
        unsafe { CoUninitialize() };
        return;
    }

    // 2. 性能与内存基准自测模式：--benchmark
    if args.iter().any(|a| a == "--benchmark") {
        run_benchmark();
        unsafe { CoUninitialize() };
        return;
    }

    // 3. 常规运行：单实例保护 + 启动原生悬浮窗与托盘
    let just_updated = args.iter().any(|a| a == "--updated");
    let guard = if just_updated {
        SingleInstanceGuard::acquire_with_retry(20, 150)
    } else {
        SingleInstanceGuard::acquire()
    };
    let _guard = match guard {
        Some(g) => g,
        None => {
            unsafe { CoUninitialize() };
            return;
        }
    };

    let _ = window::run_native_widget_loop(just_updated);
    unsafe { CoUninitialize() };
}

fn run_verify_screenshots(out_dir: &PathBuf) {
    let mut live = NativeLiveEngine::new();
    let t0 = Instant::now();
    let live_block = live.collect();
    let live_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    let overview = load_instant_cache_overview(Period::Today)
        .or_else(|| load_instant_cache_overview(Period::Week))
        .unwrap_or_else(OverviewSnapshot::default);
    let cache_ms = t1.elapsed().as_secs_f64() * 1000.0;

    match render_verification_screenshots(out_dir, &overview, &live_block.sessions) {
        Ok(paths) => {
            let (ws, priv_mb) = get_process_memory_mb();
            let report = format!(
                "VERIFY_OK\nlive_scan_ms={live_ms:.2}\ncache_load_ms={cache_ms:.2}\nlive_sessions={}\ntotal_tps={:?}\nworking_set_mb={ws:.2}\nprivate_mb={priv_mb:.2}\nfiles:\n{}\n",
                live_block.sessions.len(),
                live_block.total_tokens_per_second,
                paths.join("\n")
            );
            let _ = std::fs::write(out_dir.join("verify_report.txt"), &report);
            print!("{report}");
        }
        Err(e) => {
            let _ = std::fs::write(out_dir.join("verify_error.txt"), &e);
            eprintln!("VERIFY_ERR: {e}");
            std::process::exit(1);
        }
    }
}

fn run_benchmark() {
    let mut live = NativeLiveEngine::new();
    let mut live_times = Vec::new();
    let mut last_live = None;
    for _ in 0..8 {
        let t = Instant::now();
        last_live = Some(live.collect());
        live_times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let avg_live = live_times.iter().sum::<f64>() / live_times.len() as f64;

    let t_cache = Instant::now();
    let overview = load_instant_cache_overview(Period::Today).unwrap_or_default();
    let cache_ms = t_cache.elapsed().as_secs_f64() * 1000.0;

    let mut renderer = NativeRenderer::new().expect("renderer");
    let mut sim = aura::AuraSimState::new(99);
    let mut buf = Vec::new();
    let empty_set = std::collections::HashSet::new();
    let providers = vec!["antigravity".to_string(), "dsh".to_string()];
    let sessions = last_live.map(|b| b.sessions).unwrap_or_default();

    // 预热 + 测量 30 帧胶囊 680 tok/s（含裂纹闪电）与 30 帧展开面板 680 tok/s 渲染耗时
    let mut pill_ms = Vec::new();
    for _ in 0..30 {
        sim.step(1.0 / 60.0, 680.0, PILL_W, PILL_H, PILL_RADIUS);
        let t = Instant::now();
        let inp = RenderInput {
            surface_w: PILL_W,
            surface_h: PILL_H,
            dpi_scale: 1.5,
            card_x: 0.0,
            card_y: 0.0,
            card_w: PILL_W,
            card_h: PILL_H,
            card_r: PILL_RADIUS,
            pill_opacity: 1.0,
            panel_opacity: 0.0,
            now_ms: now_epoch_ms(),
            period: Period::Today,
            cadence_ms: 500,
            sort_by: SortMetric::Calls,
            overview: &overview,
            live_sessions: &sessions,
            active_providers: &providers,
            carousel_pos: 0.0,
            effective_tps: 680.0,
            is_demo_speed: false,
            generating_count: 1,
            syncing: false,
            loading: false,
            refreshing_pricing: false,
            opening_web: false,
            pricing_notice: None,
            update_status: &UpdateStatus::Idle,
            update_notice: None,
            error_msg: None,
            bumped_models: &empty_set,
            rank_ups: &empty_set,
            harness_scroll: 0.0,
            model_scroll: 0.0,
            open_dropdown: OpenDropdown::None,
            hovered_action: HitAction::None,
            aura: &sim,
        };
        let _ = renderer.render_into_bgra(&inp, &mut buf);
        pill_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }

    let mut panel_ms = Vec::new();
    for _ in 0..30 {
        sim.step(1.0 / 60.0, 680.0, PANEL_W, PANEL_H, PANEL_RADIUS);
        let t = Instant::now();
        let inp = RenderInput {
            surface_w: PANEL_W,
            surface_h: PANEL_H,
            dpi_scale: 1.5,
            card_x: 0.0,
            card_y: 0.0,
            card_w: PANEL_W,
            card_h: PANEL_H,
            card_r: PANEL_RADIUS,
            pill_opacity: 0.0,
            panel_opacity: 1.0,
            now_ms: now_epoch_ms(),
            period: Period::Today,
            cadence_ms: 500,
            sort_by: SortMetric::Calls,
            overview: &overview,
            live_sessions: &sessions,
            active_providers: &providers,
            carousel_pos: 0.0,
            effective_tps: 680.0,
            is_demo_speed: false,
            generating_count: 1,
            syncing: false,
            loading: false,
            refreshing_pricing: false,
            opening_web: false,
            pricing_notice: None,
            update_status: &UpdateStatus::Idle,
            update_notice: None,
            error_msg: None,
            bumped_models: &empty_set,
            rank_ups: &empty_set,
            harness_scroll: 0.0,
            model_scroll: 0.0,
            open_dropdown: OpenDropdown::None,
            hovered_action: HitAction::None,
            aura: &sim,
        };
        let _ = renderer.render_into_bgra(&inp, &mut buf);
        panel_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }

    let avg_pill = pill_ms.iter().sum::<f64>() / pill_ms.len() as f64;
    let avg_panel = panel_ms.iter().sum::<f64>() / panel_ms.len() as f64;
    let (ws, priv_mb) = get_process_memory_mb();

    let report = format!(
        "BENCHMARK_OK\navg_live_scan_ms={avg_live:.2}\ninstant_cache_ms={cache_ms:.2}\navg_pill_680tps_frame_ms={avg_pill:.2}\navg_panel_680tps_frame_ms={avg_panel:.2}\nworking_set_mb={ws:.2}\nprivate_mb={priv_mb:.2}\n"
    );
    let _ = std::fs::write("benchmark_report.txt", &report);
    print!("{report}");
}
