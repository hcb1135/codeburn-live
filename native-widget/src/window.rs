use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HWND_NOTOPMOST, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WM_USER,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::aura::{clamp01, lerp, AuraSimState};
use crate::data_engine::{
    fetch_overview_oneshot, load_instant_cache_overview, run_pricing_refresh, WebDashboardLauncher,
};
use crate::live_engine::{start_session_watchers, NativeLiveEngine};
use crate::renderer::{HitAction, NativeRenderer, RenderInput};
use crate::tray::{
    load_embedded_icon, SystemTray, CMD_CHECK_OR_APPLY_UPDATE, CMD_DEMO_LIGHTNING, CMD_DEMO_LOW,
    CMD_DEMO_MID, CMD_DEMO_RAMP, CMD_DEMO_STOP, CMD_OPEN_WEB, CMD_QUIT, CMD_REFRESH_PRICING,
    CMD_SKIP_UPDATE, CMD_TOGGLE_AUTOSTART, CMD_TOGGLE_EXPAND, CMD_TOGGLE_TOPMOST, WM_TRAY_ICON,
};
use crate::types::{
    eval_live_session_rate, format_cost, format_tps, now_epoch_ms, DemoSpeedCmd, LiveSession,
    LiveSessionsBlock, OpenDropdown, OverviewSnapshot, Period, PricingRefreshResult, SortMetric,
    UpdateStatus, APP_VERSION, CADENCE_CHOICES, PANEL_H, PANEL_RADIUS, PANEL_W, PILL_H,
    PILL_RADIUS, PILL_W,
};
use crate::updater::{
    check_for_update, download_and_verify_installer, is_version_skipped, load_updater_settings,
    load_updater_state, next_auto_update_delay_secs, save_updater_state, should_notify_version,
};
use crate::win_util::{
    compute_expanded_bounds, get_autostart_enabled, get_work_area_for_point,
    launch_installer_autoupdate, set_autostart_enabled, show_confirm_dialog, show_info_dialog,
    snap_bounds_to_work_area_edge, to_wide, Bounds, EDGE_SNAP_MARGIN, EDGE_SNAP_THRESHOLD,
};

const WM_WAKE_EVENTS: u32 = WM_USER + 102;
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const TIMER_FRAME: usize = 1;
const TIMER_HOVER: usize = 2;

enum BgEvent {
    LiveUpdate(LiveSessionsBlock),
    OverviewUpdate { period: Period, result: Result<OverviewSnapshot, String> },
    PricingDone(PricingRefreshResult),
    UpdateCheckDone { manual: bool, status: UpdateStatus },
    UserConfirmedUpdate,
    UpdateProgress { version: String, percent: u8 },
    UpdateInstallDone { version: String, result: Result<(), String> },
}

enum BgRequest {
    FetchOverview { period: Period, force: bool },
    RefreshPricing,
    CheckUpdate { manual: bool },
    SystemResumed,
    InstallUpdate { version: String, url: String, sha256: String, size: u64 },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MorphState {
    Collapsed,
    Expanding,
    Expanded,
    Collapsing,
}

enum DemoMode {
    None,
    Ramp { started: Instant },
    Constant { tps: f64, ends: Instant },
}

/// 零重分配 DIB Section 分层窗口提交器（仅尺寸变动时重建 GDI 位图）
struct LayeredBlitter {
    mem_dc: HDC,
    hbmp: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    pw: u32,
    ph: u32,
}

impl LayeredBlitter {
    fn new() -> Self {
        Self {
            mem_dc: HDC::default(),
            hbmp: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            pw: 0,
            ph: 0,
        }
    }

    fn ensure(&mut self, pw: u32, ph: u32) -> bool {
        if self.pw == pw && self.ph == ph && !self.bits.is_null() {
            return true;
        }
        self.destroy();
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return false;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: pw as i32,
                    biHeight: -(ph as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut ptr, None, 0) else {
                let _ = DeleteDC(dc);
                return false;
            };
            if ptr.is_null() {
                let _ = DeleteObject(bmp);
                let _ = DeleteDC(dc);
                return false;
            }
            let old = SelectObject(dc, bmp);
            self.mem_dc = dc;
            self.hbmp = bmp;
            self.old_obj = old;
            self.bits = ptr as *mut u8;
            self.pw = pw;
            self.ph = ph;
            true
        }
    }

    fn present(&mut self, hwnd: HWND, x: i32, y: i32, pw: u32, ph: u32, bgra: &[u8]) {
        if !self.ensure(pw, ph) {
            return;
        }
        let expected = (pw * ph * 4) as usize;
        if bgra.len() < expected {
            return;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), self.bits, expected);
            let dst_pt = POINT { x, y };
            let src_pt = POINT { x: 0, y: 0 };
            let sz = SIZE {
                cx: pw as i32,
                cy: ph as i32,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                hwnd,
                HDC::default(),
                Some(&dst_pt),
                Some(&sz),
                self.mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
    }

    fn destroy(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_obj.is_invalid() {
                    SelectObject(self.mem_dc, self.old_obj);
                }
                if !self.hbmp.is_invalid() {
                    let _ = DeleteObject(self.hbmp);
                }
                let _ = DeleteDC(self.mem_dc);
            }
            self.mem_dc = HDC::default();
            self.hbmp = HBITMAP::default();
            self.old_obj = HGDIOBJ::default();
            self.bits = std::ptr::null_mut();
            self.pw = 0;
            self.ph = 0;
        }
    }
}

impl Drop for LayeredBlitter {
    fn drop(&mut self) {
        self.destroy();
    }
}

struct WidgetAppState {
    hwnd: HWND,
    dpi_scale: f32,
    always_on_top: bool,
    tray: Option<SystemTray>,
    renderer: NativeRenderer,
    blitter: LayeredBlitter,
    pixel_buf: Vec<u8>,

    // 窗口物理坐标与形变动画状态
    pill_pos: (i32, i32), // 收起胶囊左上角物理屏幕坐标
    win_pos: (i32, i32),  // 当前分层窗口左上角物理屏幕坐标
    anchor_dip: (f32, f32),
    morph: MorphState,
    morph_started: Instant,
    morph_progress: f32, // 0 = pill, 1 = expanded panel

    // 拖拽与悬停展开控制
    dragging: bool,
    drag_moved: bool,
    drag_start_cursor: POINT,
    drag_start_win: (i32, i32),
    hold_open: bool,
    update_hold_open: bool,
    enter_ticks: u32,
    leave_ticks: u32,
    hovered_action: HitAction,

    // 业务状态
    period: Period,
    cadence_ms: Arc<AtomicU64>,
    sort_by: SortMetric,
    overview: OverviewSnapshot,
    live_sessions: Vec<LiveSession>,
    active_providers: Vec<String>,
    featured_provider: Option<String>,
    last_activity_by_provider: HashMap<String, i64>,
    last_switch_at: Instant,
    // 胶囊体 Harness 3D 圆柱轮播弹簧状态
    carousel_pos: f32,
    carousel_target: f32,
    carousel_vel: f32,
    last_auto_rotate_at: Instant,
    prev_ranks: HashMap<String, usize>,
    prev_calls: HashMap<String, u64>,
    bumped_models: HashSet<String>,
    rank_ups: HashSet<String>,
    highlight_until: Option<Instant>,
    demo_mode: DemoMode,

    syncing: bool,
    loading: bool,
    refreshing_pricing: bool,
    opening_web: bool,
    pricing_notice: Option<(String, Instant)>,
    update_status: UpdateStatus,
    update_notice: Option<(String, Instant)>,
    error_msg: Option<String>,
    harness_scroll: f32,
    model_scroll: f32,
    open_dropdown: OpenDropdown,

    // 光效物理模拟 & 帧时钟
    aura: AuraSimState,
    last_frame_at: Instant,
    anim_timer_active: bool,
    needs_repaint: bool,

    // 后台线程与外部工具
    bg_tx: mpsc::Sender<BgEvent>,
    bg_rx: mpsc::Receiver<BgEvent>,
    bg_req_tx: mpsc::Sender<BgRequest>,
    web_launcher: WebDashboardLauncher,
    _watcher_keepalive: Option<notify::RecommendedWatcher>,
    shutdown_flag: Arc<AtomicBool>,
}

impl WidgetAppState {
    fn compute_live_total_tps(&self, now_ms: i64) -> (f64, usize) {
        let mut session_sum = 0.0_f64;
        let mut generating_count = 0usize;
        for s in &self.live_sessions {
            let (_, is_gen, decayed_tps) = eval_live_session_rate(s, now_ms);
            if is_gen {
                generating_count += 1;
            }
            session_sum += decayed_tps;
        }
        let total = if session_sum >= 0.5 {
            (session_sum * 10.0).round() / 10.0
        } else {
            0.0
        };
        (total, generating_count)
    }

    fn current_demo_tps(&mut self) -> Option<f64> {
        match self.demo_mode {
            DemoMode::None => None,
            DemoMode::Constant { tps, ends } => {
                if Instant::now() >= ends {
                    self.demo_mode = DemoMode::None;
                    None
                } else {
                    Some(tps)
                }
            }
            DemoMode::Ramp { started } => {
                let elapsed = started.elapsed().as_secs_f64();
                if elapsed >= 15.0 {
                    self.demo_mode = DemoMode::None;
                    return None;
                }
                const KF: &[(f64, f64)] = &[
                    (0.0, 20.0),
                    (2.2, 115.0),
                    (4.8, 330.0),
                    (7.0, 520.0),
                    (9.4, 760.0),
                    (11.4, 540.0),
                    (13.2, 130.0),
                    (14.6, 0.0),
                ];
                if elapsed <= KF[0].0 {
                    return Some(KF[0].1);
                }
                for i in 1..KF.len() {
                    let (t0, v0) = KF[i - 1];
                    let (t1, v1) = KF[i];
                    if elapsed <= t1 {
                        let frac = (elapsed - t0) / (t1 - t0).max(0.001);
                        return Some(((v0 + (v1 - v0) * frac) * 10.0).round() / 10.0);
                    }
                }
                Some(0.0)
            }
        }
    }

    fn apply_demo_cmd(&mut self, cmd: DemoSpeedCmd) {
        match cmd {
            DemoSpeedCmd::Stop => self.demo_mode = DemoMode::None,
            DemoSpeedCmd::Ramp => {
                self.demo_mode = DemoMode::Ramp {
                    started: Instant::now(),
                };
            }
            DemoSpeedCmd::Constant { tps, duration_ms } => {
                self.demo_mode = DemoMode::Constant {
                    tps,
                    ends: Instant::now() + Duration::from_millis(duration_ms),
                };
            }
        }
        self.ensure_anim_timer();
        self.needs_repaint = true;
        self.paint_now();
    }

    fn ensure_anim_timer(&mut self) {
        if !self.anim_timer_active {
            unsafe {
                SetTimer(self.hwnd, TIMER_FRAME, 16, None);
            }
            self.anim_timer_active = true;
            self.last_frame_at = Instant::now();
        }
    }

    fn stop_anim_timer(&mut self) {
        if self.anim_timer_active {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_FRAME);
            }
            self.anim_timer_active = false;
        }
    }

    fn begin_expand(&mut self) {
        if matches!(self.morph, MorphState::Expanded | MorphState::Expanding) {
            return;
        }
        let pill_pw = (PILL_W * self.dpi_scale).round() as i32;
        let pill_ph = (PILL_H * self.dpi_scale).round() as i32;
        let exp_pw = (PANEL_W * self.dpi_scale).round() as i32;
        let exp_ph = (PANEL_H * self.dpi_scale).round() as i32;

        let wa = get_work_area_for_point(self.pill_pos.0 + pill_pw / 2, self.pill_pos.1 + pill_ph / 2);
        let pill_bounds = Bounds {
            x: self.pill_pos.0,
            y: self.pill_pos.1,
            width: pill_pw,
            height: pill_ph,
        };
        let exp_bounds = compute_expanded_bounds(pill_bounds, wa, exp_pw, exp_ph);
        self.win_pos = (exp_bounds.x, exp_bounds.y);
        self.anchor_dip = (
            (self.pill_pos.0 - exp_bounds.x) as f32 / self.dpi_scale,
            (self.pill_pos.1 - exp_bounds.y) as f32 / self.dpi_scale,
        );
        self.morph = MorphState::Expanding;
        self.morph_started = Instant::now();
        self.leave_ticks = 0;
        self.enter_ticks = 0;
        self.ensure_anim_timer();
        self.needs_repaint = true;
        self.paint_now();
    }

    fn begin_collapse(&mut self) {
        if matches!(self.morph, MorphState::Collapsed | MorphState::Collapsing) {
            return;
        }
        self.morph = MorphState::Collapsing;
        self.morph_started = Instant::now();
        self.open_dropdown = OpenDropdown::None;
        self.hovered_action = HitAction::None;
        self.leave_ticks = 0;
        self.enter_ticks = 0;
        self.ensure_anim_timer();
        self.needs_repaint = true;
    }

    fn tick_hover(&mut self) {
        if self.dragging || self.hold_open || self.update_hold_open {
            return;
        }
        let mut pt = POINT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err() {
                return;
            }
        }
        match self.morph {
            MorphState::Collapsed => {
                let pw = (PILL_W * self.dpi_scale).round() as i32;
                let ph = (PILL_H * self.dpi_scale).round() as i32;
                let inside = pt.x >= self.pill_pos.0
                    && pt.x <= self.pill_pos.0 + pw
                    && pt.y >= self.pill_pos.1
                    && pt.y <= self.pill_pos.1 + ph;
                if inside {
                    self.enter_ticks += 1;
                    // 约 120ms 悬停即平滑展开，避免路过误触又响应极快
                    if self.enter_ticks >= 3 {
                        self.begin_expand();
                    }
                } else {
                    self.enter_ticks = 0;
                }
            }
            MorphState::Expanded => {
                let ew = (PANEL_W * self.dpi_scale).round() as i32;
                let eh = (PANEL_H * self.dpi_scale).round() as i32;
                let margin = 12;
                let inside = pt.x >= self.win_pos.0 - margin
                    && pt.x <= self.win_pos.0 + ew + margin
                    && pt.y >= self.win_pos.1 - margin
                    && pt.y <= self.win_pos.1 + eh + margin;
                if !inside {
                    self.leave_ticks += 1;
                    if self.leave_ticks >= 6 {
                        self.begin_collapse();
                    }
                } else {
                    self.leave_ticks = 0;
                }
            }
            _ => {}
        }
    }

    fn drain_bg_events(&mut self) {
        let mut changed = false;
        while let Ok(ev) = self.bg_rx.try_recv() {
            changed = true;
            match ev {
                BgEvent::LiveUpdate(block) => {
                    self.live_sessions = block.sessions;
                    self.update_active_providers();
                    let now_ms = now_epoch_ms();
                    let (tps, gen_cnt) = self.compute_live_total_tps(now_ms);
                    if tps >= 0.5 || gen_cnt > 0 {
                        self.ensure_anim_timer();
                    }
                    if let Some(tray) = &self.tray {
                        let tip = if tps >= 0.5 {
                            format!(
                                "CodeBurn Live v{} · {} · ⚡ {} tok/s",
                                APP_VERSION,
                                format_cost(self.overview.cost),
                                format_tps(tps)
                            )
                        } else {
                            format!(
                                "CodeBurn Live v{} · {}",
                                APP_VERSION,
                                format_cost(self.overview.cost)
                            )
                        };
                        tray.update_tooltip(&tip);
                    }
                }
                BgEvent::OverviewUpdate { period, result } => {
                    self.syncing = false;
                    self.loading = false;
                    if period != self.period {
                        continue;
                    }
                    match result {
                        Ok(snap) => {
                            self.update_model_diffs(&snap);
                            self.overview = snap;
                            self.error_msg = None;
                        }
                        Err(e) => {
                            self.error_msg = Some(e);
                        }
                    }
                }
                BgEvent::PricingDone(res) => {
                    self.refreshing_pricing = false;
                    self.pricing_notice = Some((res.summary, Instant::now() + Duration::from_secs(7)));
                    if res.ok {
                        self.trigger_overview_fetch(true);
                    }
                }
                BgEvent::UpdateCheckDone { manual, status } => {
                    match &status {
                        UpdateStatus::Available { version, notes, .. } => {
                            let ver_str = version.clone();
                            let notes_str = notes.trim().to_string();
                            let mut upd_state = load_updater_state();
                            if !manual && is_version_skipped(&upd_state, &ver_str) {
                                // 后台静默检查尊重用户的“跳过此版本”选择
                                self.update_status = UpdateStatus::Idle;
                                continue;
                            }
                            if manual && is_version_skipped(&upd_state, &ver_str) {
                                upd_state.skipped_version = None;
                                save_updater_state(&upd_state);
                            }
                            self.update_status = status;
                            self.update_notice = None;
                            if manual {
                                // 手动检查发现新版本：独立线程弹出清晰确认框，点「是」立即开始下载更新
                                let tx = self.bg_tx.clone();
                                let hwnd_raw = self.hwnd.0 as isize;
                                std::thread::spawn(move || {
                                    let body = if notes_str.is_empty() {
                                        format!(
                                            "发现新版本 v{ver_str}（当前版本 v{APP_VERSION}）。\n\n是否立即下载并安装更新？"
                                        )
                                    } else {
                                        format!(
                                            "发现新版本 v{ver_str}（当前版本 v{APP_VERSION}）\n\n更新内容：\n{notes_str}\n\n是否立即下载并安装更新？"
                                        )
                                    };
                                    if show_confirm_dialog("CodeBurn Live 发现新版本", &body) {
                                        let _ = tx.send(BgEvent::UserConfirmedUpdate);
                                        unsafe {
                                            let _ = PostMessageW(
                                                HWND(hwnd_raw as *mut _),
                                                WM_WAKE_EVENTS,
                                                WPARAM(0),
                                                LPARAM(0),
                                            );
                                        }
                                    }
                                });
                            } else if should_notify_version(&upd_state, &ver_str) {
                                // 同一新版本只弹一次系统托盘气泡（防每 6 小时重复打扰），绿点与更新按钮常驻
                                upd_state.last_notified_version = Some(ver_str.clone());
                                save_updater_state(&upd_state);
                                if let Some(tray) = &self.tray {
                                    tray.show_balloon(
                                        &format!("发现新版本 v{ver_str}"),
                                        "展开面板或右键托盘菜单即可一键更新。",
                                    );
                                }
                            }
                        }
                        UpdateStatus::UpToDate => {
                            self.update_status = UpdateStatus::Idle;
                            if manual {
                                self.update_notice = Some((
                                    format!("已是最新版本 v{APP_VERSION}"),
                                    Instant::now() + Duration::from_secs(6),
                                ));
                                std::thread::spawn(|| {
                                    show_info_dialog(
                                        "CodeBurn Live 检查更新",
                                        &format!("当前已是最新版本 v{APP_VERSION}，无需更新。"),
                                        false,
                                    );
                                });
                            }
                        }
                        UpdateStatus::NotConfigured => {
                            self.update_status = UpdateStatus::Idle;
                            if manual {
                                self.update_notice = Some((
                                    "请先配置 GitHub 更新源".into(),
                                    Instant::now() + Duration::from_secs(7),
                                ));
                                std::thread::spawn(|| {
                                    show_info_dialog(
                                        "CodeBurn Live 检查更新",
                                        "尚未配置自动更新源（~/.config/codeburn/updater.json）。",
                                        true,
                                    );
                                });
                            }
                        }
                        UpdateStatus::Error(e) => {
                            let err_msg = e.clone();
                            self.update_status = UpdateStatus::Idle;
                            if manual {
                                self.update_notice = Some((
                                    format!("检查更新失败: {err_msg}"),
                                    Instant::now() + Duration::from_secs(7),
                                ));
                                std::thread::spawn(move || {
                                    show_info_dialog(
                                        "CodeBurn Live 检查更新失败",
                                        &format!("检查更新时遇到问题：\n{err_msg}"),
                                        true,
                                    );
                                });
                            }
                        }
                        _ => {
                            self.update_status = status;
                        }
                    }
                }
                BgEvent::UserConfirmedUpdate => {
                    if matches!(self.update_status, UpdateStatus::Available { .. }) {
                        self.trigger_check_or_install_update();
                    }
                }
                BgEvent::UpdateProgress { version, percent } => {
                    self.update_status = UpdateStatus::Downloading { version, percent };
                    if let Some(tray) = &self.tray {
                        tray.update_tooltip(&format!(
                            "CodeBurn Live · 正在下载更新 ({percent}%)…"
                        ));
                    }
                }
                BgEvent::UpdateInstallDone { version, result } => {
                    self.update_hold_open = false;
                    match result {
                        Ok(()) => {
                            self.update_status = UpdateStatus::Installing { version };
                            self.paint_now();
                            // 安装程序已带着 /AUTOUPDATE 进度窗口成功启动，主动优雅退出以释放托盘、文件锁与单实例互斥锁
                            unsafe {
                                let _ = DestroyWindow(self.hwnd);
                            }
                            return;
                        }
                        Err(e) => {
                            let err_msg = e.clone();
                            self.update_status = UpdateStatus::Idle;
                            self.update_notice = Some((
                                format!("更新失败: {err_msg}"),
                                Instant::now() + Duration::from_secs(8),
                            ));
                            std::thread::spawn(move || {
                                show_info_dialog(
                                    "CodeBurn Live 更新失败",
                                    &format!("下载或启动安装程序失败：\n{err_msg}"),
                                    true,
                                );
                            });
                        }
                    }
                }
            }
        }
        if changed {
            self.needs_repaint = true;
            if !self.anim_timer_active {
                self.paint_now();
            }
        }
    }

    /// 将 3D 轮播平滑滚动至目标槽位索引；N=2 或自动轮播强制向前单向绕柱，N>=3 活动切入走最短弧
    fn roll_carousel_to_index(&mut self, target_idx: usize, force_forward: bool) {
        let n = self.active_providers.len();
        if n <= 1 {
            self.carousel_pos = 0.0;
            self.carousel_target = 0.0;
            self.carousel_vel = 0.0;
            return;
        }
        let nf = n as f32;
        let cur_mod = self.carousel_target.rem_euclid(nf);
        let mut delta = (target_idx as f32 - cur_mod).rem_euclid(nf);
        if delta < 1e-4 || (nf - delta).abs() < 1e-4 {
            return;
        }
        if !force_forward && n >= 3 && delta > nf * 0.5 {
            delta -= nf;
        }
        self.carousel_target += delta;
        self.last_auto_rotate_at = Instant::now();
        self.ensure_anim_timer();
        self.needs_repaint = true;
    }

    /// 活动优先 + 自动轮播：多 Harness 且胶囊收起空闲满 4.2 秒后，自动向前 3D 滚转展示下一个 Harness
    fn tick_auto_carousel(&mut self) {
        const AUTO_CAROUSEL_INTERVAL: Duration = Duration::from_millis(4200);
        let n = self.active_providers.len();
        if n <= 1 || self.morph != MorphState::Collapsed || self.dragging {
            return;
        }
        if (self.carousel_target - self.carousel_pos).abs() >= 0.01
            || self.carousel_vel.abs() >= 0.02
        {
            return;
        }
        if self.last_auto_rotate_at.elapsed() < AUTO_CAROUSEL_INTERVAL {
            return;
        }
        let cur_idx = self.carousel_target.rem_euclid(n as f32).round() as usize % n;
        let next_idx = (cur_idx + 1) % n;
        self.featured_provider = Some(self.active_providers[next_idx].clone());
        // 注意：自动轮播不刷新 last_switch_at，确保新活动到达时可立即抢占（活动优先）
        self.roll_carousel_to_index(next_idx, true);
    }

    fn update_active_providers(&mut self) {
        let mut present: HashSet<String> = HashSet::new();
        let mut latest_by_prov: HashMap<String, i64> = HashMap::new();
        for s in &self.live_sessions {
            present.insert(s.provider.clone());
            let e = latest_by_prov.entry(s.provider.clone()).or_insert(0);
            if s.last_activity_ms > *e {
                *e = s.last_activity_ms;
            }
        }
        if present.is_empty() {
            self.active_providers.clear();
            self.last_activity_by_provider.clear();
            self.featured_provider = None;
            self.carousel_pos = 0.0;
            self.carousel_target = 0.0;
            self.carousel_vel = 0.0;
            return;
        }

        // 保持 3D 圆柱上的物理槽位顺序稳定：已存在的 Harness 不因最新活动排序而互换座位，新加入的追加到末尾
        let mut list: Vec<String> = self
            .active_providers
            .iter()
            .filter(|p| present.contains(*p))
            .cloned()
            .collect();
        for s in &self.live_sessions {
            if !list.contains(&s.provider) {
                list.push(s.provider.clone());
            }
        }

        let mut triggered: Option<String> = None;
        let mut triggered_ms = -1i64;
        for (prov, &ms) in &latest_by_prov {
            let prev = self.last_activity_by_provider.get(prov).copied();
            if prev.map(|p| ms > p).unwrap_or(true) && ms > triggered_ms {
                triggered_ms = ms;
                triggered = Some(prov.clone());
            }
        }
        self.last_activity_by_provider = latest_by_prov;

        let list_changed = list != self.active_providers;
        let prev_featured = self.featured_provider.clone();
        self.active_providers = list;

        // 当圆柱槽位数量或成员发生变化时，先将当前视觉正前方的 Harness 锚定到新列表索引，避免无故瞬移
        if list_changed {
            if self.active_providers.len() <= 1 {
                self.carousel_pos = 0.0;
                self.carousel_target = 0.0;
                self.carousel_vel = 0.0;
            } else if let Some(anchor_idx) = prev_featured
                .as_deref()
                .and_then(|p| self.active_providers.iter().position(|x| x == p))
            {
                let frac = (self.carousel_pos - self.carousel_target).clamp(-0.5, 0.5);
                self.carousel_target = anchor_idx as f32;
                self.carousel_pos = anchor_idx as f32 + frac;
            } else {
                self.carousel_pos = 0.0;
                self.carousel_target = 0.0;
                self.carousel_vel = 0.0;
            }
        }

        let keep = self
            .featured_provider
            .as_ref()
            .is_some_and(|p| self.active_providers.contains(p));
        if !keep {
            let chosen = triggered.or_else(|| self.active_providers.first().cloned());
            self.featured_provider = chosen.clone();
            self.last_switch_at = Instant::now();
            self.last_auto_rotate_at = Instant::now();
            if let Some(idx) = chosen
                .as_deref()
                .and_then(|p| self.active_providers.iter().position(|x| x == p))
            {
                if self.active_providers.len() > 1 {
                    self.roll_carousel_to_index(idx, false);
                }
            }
        } else if let Some(trig) = triggered {
            if Some(&trig) == self.featured_provider.as_ref() {
                // 当前正前方的 Harness 正在持续活跃：顺延自动轮播倒计时，保持焦点不乱切
                self.last_auto_rotate_at = Instant::now();
            } else if self.last_switch_at.elapsed() >= Duration::from_secs(2) {
                self.featured_provider = Some(trig.clone());
                self.last_switch_at = Instant::now();
                if let Some(idx) = self.active_providers.iter().position(|x| x == &trig) {
                    self.roll_carousel_to_index(idx, false);
                }
            }
        }
    }

    fn update_model_diffs(&mut self, next: &OverviewSnapshot) {
        let mut sorted = next.models.clone();
        sorted.sort_by(|a, b| b.calls.cmp(&a.calls));
        let mut bumped = HashSet::new();
        let mut ups = HashSet::new();
        let mut new_ranks = HashMap::new();
        let mut new_calls = HashMap::new();
        for (idx, m) in sorted.iter().enumerate() {
            new_ranks.insert(m.name.clone(), idx);
            new_calls.insert(m.name.clone(), m.calls);
            if let Some(&pc) = self.prev_calls.get(&m.name) {
                if m.calls > pc {
                    bumped.insert(m.name.clone());
                }
            }
            if let Some(&pr) = self.prev_ranks.get(&m.name) {
                if idx < pr {
                    ups.insert(m.name.clone());
                }
            }
        }
        self.prev_ranks = new_ranks;
        self.prev_calls = new_calls;
        if !bumped.is_empty() || !ups.is_empty() {
            self.bumped_models = bumped;
            self.rank_ups = ups;
            self.highlight_until = Some(Instant::now() + Duration::from_millis(1600));
        }
    }

    fn trigger_overview_fetch(&mut self, force: bool) {
        self.syncing = true;
        let _ = self.bg_req_tx.send(BgRequest::FetchOverview {
            period: self.period,
            force,
        });
        self.needs_repaint = true;
    }

    fn step_frame_and_paint(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame_at).as_secs_f32().clamp(0.001, 0.05);
        self.last_frame_at = now;

        if let Some(until) = self.highlight_until {
            if now >= until {
                self.bumped_models.clear();
                self.rank_ups.clear();
                self.highlight_until = None;
                self.needs_repaint = true;
            }
        }
        if let Some((_, until)) = &self.pricing_notice {
            if now >= *until {
                self.pricing_notice = None;
                self.needs_repaint = true;
            }
        }
        if let Some((_, until)) = &self.update_notice {
            if now >= *until {
                self.update_notice = None;
                self.needs_repaint = true;
            }
        }

        // 推进胶囊 <-> 实时面板形变缓动
        let mut morph_active = false;
        match self.morph {
            MorphState::Collapsed => self.morph_progress = 0.0,
            MorphState::Expanded => self.morph_progress = 1.0,
            MorphState::Expanding => {
                let raw = clamp01(self.morph_started.elapsed().as_secs_f32() / 0.28);
                // cubic-out
                self.morph_progress = 1.0 - (1.0 - raw).powi(3);
                if raw >= 1.0 {
                    self.morph = MorphState::Expanded;
                    self.morph_progress = 1.0;
                } else {
                    morph_active = true;
                }
            }
            MorphState::Collapsing => {
                let raw = clamp01(self.morph_started.elapsed().as_secs_f32() / 0.25);
                self.morph_progress = (1.0 - raw).powi(2);
                if raw >= 1.0 {
                    self.morph = MorphState::Collapsed;
                    self.morph_progress = 0.0;
                    self.win_pos = self.pill_pos;
                } else {
                    morph_active = true;
                }
            }
        }

        let now_ms = now_epoch_ms();
        let (live_tps, gen_cnt) = self.compute_live_total_tps(now_ms);
        let demo_tps = self.current_demo_tps();
        let effective_tps = demo_tps.unwrap_or(live_tps);
        // 有活跃生成任务但暂未拿到实测速率时，仅用温和基线驱动流光，绝不污染展示数字
        let aura_target_tps = if effective_tps >= 0.5 {
            effective_tps
        } else if gen_cnt > 0 && demo_tps.is_none() {
            16.0
        } else {
            0.0
        };

        let (card_w, card_h, card_r) = self.current_card_dims();
        let aura_alive = self.aura.step(dt, aura_target_tps, card_w, card_h, card_r);

        // 推进胶囊体 Harness 3D 轮播弹簧（临界微弹性阻尼，起转利落、落位沉稳、静止零开销）
        let mut carousel_active = false;
        let diff = self.carousel_target - self.carousel_pos;
        if diff.abs() > 0.0015 || self.carousel_vel.abs() > 0.008 {
            let omega = 9.5_f32;
            let zeta = 0.88_f32;
            let accel = omega * omega * diff - 2.0 * zeta * omega * self.carousel_vel;
            self.carousel_vel += accel * dt;
            self.carousel_pos += self.carousel_vel * dt;
            if (self.carousel_target - self.carousel_pos).abs() <= 0.0015
                && self.carousel_vel.abs() <= 0.008
            {
                self.carousel_pos = self.carousel_target;
                self.carousel_vel = 0.0;
                let nf = self.active_providers.len().max(1) as f32;
                if self.carousel_target.abs() > nf * 64.0 {
                    let wrapped = self.carousel_target.rem_euclid(nf);
                    self.carousel_target = wrapped;
                    self.carousel_pos = wrapped;
                }
                self.needs_repaint = true;
            } else {
                carousel_active = true;
            }
        }

        if morph_active || aura_alive || carousel_active || demo_tps.is_some() || self.needs_repaint
        {
            self.paint_now();
            self.needs_repaint = false;
        }

        // 无形变、无光效、无 3D 轮播、无演示时自动停帧，实现待机 0.0% CPU 占用！
        if !morph_active && !aura_alive && !carousel_active && demo_tps.is_none() {
            self.stop_anim_timer();
        }
    }

    fn current_card_dims(&self) -> (f32, f32, f32) {
        let t = self.morph_progress;
        let w = lerp(PILL_W, PANEL_W, t);
        let h = lerp(PILL_H, PANEL_H, t);
        let r = lerp(PILL_RADIUS, PANEL_RADIUS, t);
        (w, h, r)
    }

    fn paint_now(&mut self) {
        let now_ms = now_epoch_ms();
        let (live_tps, generating_count) = self.compute_live_total_tps(now_ms);
        let demo_tps = self.current_demo_tps();
        let effective_tps = demo_tps.unwrap_or(live_tps);
        let is_demo = demo_tps.is_some();

        let (surface_w, surface_h, card_x, card_y, card_w, card_h, card_r) =
            if self.morph == MorphState::Collapsed {
                (PILL_W, PILL_H, 0.0, 0.0, PILL_W, PILL_H, PILL_RADIUS)
            } else {
                let t = self.morph_progress;
                let cw = lerp(PILL_W, PANEL_W, t);
                let ch = lerp(PILL_H, PANEL_H, t);
                let cr = lerp(PILL_RADIUS, PANEL_RADIUS, t);
                let cx = lerp(self.anchor_dip.0, 0.0, t);
                let cy = lerp(self.anchor_dip.1, 0.0, t);
                (PANEL_W, PANEL_H, cx, cy, cw, ch, cr)
            };

        let pill_opacity = clamp01(1.0 - self.morph_progress * 2.6);
        let panel_opacity = clamp01((self.morph_progress - 0.35) / 0.65);

        let notice_ref = self.pricing_notice.as_ref().map(|(s, _)| s.as_str());
        let upd_notice_ref = self.update_notice.as_ref().map(|(s, _)| s.as_str());
        let input = RenderInput {
            surface_w,
            surface_h,
            dpi_scale: self.dpi_scale,
            card_x,
            card_y,
            card_w,
            card_h,
            card_r,
            pill_opacity,
            panel_opacity,
            now_ms,
            period: self.period,
            cadence_ms: self.cadence_ms.load(Ordering::Relaxed),
            sort_by: self.sort_by,
            overview: &self.overview,
            live_sessions: &self.live_sessions,
            active_providers: &self.active_providers,
            carousel_pos: self.carousel_pos,
            effective_tps,
            is_demo_speed: is_demo,
            generating_count,
            syncing: self.syncing,
            loading: self.loading,
            refreshing_pricing: self.refreshing_pricing,
            opening_web: self.opening_web,
            pricing_notice: notice_ref,
            update_status: &self.update_status,
            update_notice: upd_notice_ref,
            error_msg: self.error_msg.as_deref(),
            bumped_models: &self.bumped_models,
            rank_ups: &self.rank_ups,
            harness_scroll: self.harness_scroll,
            model_scroll: self.model_scroll,
            open_dropdown: self.open_dropdown,
            hovered_action: self.hovered_action,
            aura: &self.aura,
        };

        if let Ok((pw, ph)) = self.renderer.render_into_bgra(&input, &mut self.pixel_buf) {
            let (wx, wy) = if self.morph == MorphState::Collapsed {
                self.pill_pos
            } else {
                self.win_pos
            };
            self.blitter.present(self.hwnd, wx, wy, pw, ph, &self.pixel_buf);
        }
    }

    fn toggle_dropdown(&mut self, target: OpenDropdown) {
        self.open_dropdown = if self.open_dropdown == target {
            OpenDropdown::None
        } else {
            target
        };
        self.hovered_action = HitAction::None;
        self.leave_ticks = 0;
        self.paint_now();
    }

    fn select_dropdown_item(&mut self, idx: usize) {
        match self.open_dropdown {
            OpenDropdown::Period => {
                if let Some(&chosen) = Period::ALL.get(idx) {
                    if chosen != self.period {
                        self.period = chosen;
                        self.model_scroll = 0.0;
                        if let Some(cached) = load_instant_cache_overview(chosen) {
                            self.overview = cached;
                        }
                        self.trigger_overview_fetch(true);
                    }
                }
            }
            OpenDropdown::Cadence => {
                if let Some(&(ms, _)) = CADENCE_CHOICES.get(idx) {
                    self.cadence_ms.store(ms, Ordering::Relaxed);
                }
            }
            OpenDropdown::None => {}
        }
        self.open_dropdown = OpenDropdown::None;
        self.hovered_action = HitAction::None;
        self.leave_ticks = 0;
        self.paint_now();
    }

    fn trigger_check_or_install_update(&mut self) {
        match self.update_status.clone() {
            UpdateStatus::Available { version, url, sha256, size, .. } => {
                // 下载期间自动展开并锁定面板，实时展示下载进度条
                self.update_hold_open = true;
                self.begin_expand();
                self.update_status = UpdateStatus::Downloading {
                    version: version.clone(),
                    percent: 0,
                };
                self.update_notice = None;
                let _ = self.bg_req_tx.send(BgRequest::InstallUpdate {
                    version,
                    url,
                    sha256,
                    size,
                });
                self.paint_now();
            }
            UpdateStatus::Checking
            | UpdateStatus::Downloading { .. }
            | UpdateStatus::Installing { .. } => {}
            _ => {
                self.update_status = UpdateStatus::Checking;
                self.update_notice = None;
                let _ = self.bg_req_tx.send(BgRequest::CheckUpdate { manual: true });
                self.paint_now();
            }
        }
    }

    fn handle_tray_command(&mut self, cmd: u32) {
        match cmd {
            CMD_TOGGLE_EXPAND => {
                if self.morph == MorphState::Expanded || self.morph == MorphState::Expanding {
                    self.begin_collapse();
                } else {
                    self.begin_expand();
                }
            }
            CMD_OPEN_WEB => {
                self.opening_web = true;
                self.paint_now();
                self.web_launcher.open_async();
                self.opening_web = false;
            }
            CMD_DEMO_RAMP => self.apply_demo_cmd(DemoSpeedCmd::Ramp),
            CMD_DEMO_LOW => self.apply_demo_cmd(DemoSpeedCmd::Constant {
                tps: 90.0,
                duration_ms: 12_000,
            }),
            CMD_DEMO_MID => self.apply_demo_cmd(DemoSpeedCmd::Constant {
                tps: 340.0,
                duration_ms: 12_000,
            }),
            CMD_DEMO_LIGHTNING => self.apply_demo_cmd(DemoSpeedCmd::Constant {
                tps: 680.0,
                duration_ms: 12_000,
            }),
            CMD_DEMO_STOP => self.apply_demo_cmd(DemoSpeedCmd::Stop),
            CMD_REFRESH_PRICING => {
                if !self.refreshing_pricing {
                    self.refreshing_pricing = true;
                    let _ = self.bg_req_tx.send(BgRequest::RefreshPricing);
                    self.paint_now();
                }
            }
            CMD_CHECK_OR_APPLY_UPDATE => {
                self.trigger_check_or_install_update();
            }
            CMD_SKIP_UPDATE => {
                if let UpdateStatus::Available { version, .. } = self.update_status.clone() {
                    let mut st = load_updater_state();
                    st.skipped_version = Some(version.clone());
                    save_updater_state(&st);
                    self.update_status = UpdateStatus::Idle;
                    self.update_notice = Some((
                        format!("已跳过更新 v{version}"),
                        Instant::now() + Duration::from_secs(5),
                    ));
                    self.paint_now();
                }
            }
            CMD_TOGGLE_TOPMOST => {
                self.always_on_top = !self.always_on_top;
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        if self.always_on_top { HWND_TOPMOST } else { HWND_NOTOPMOST },
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            }
            CMD_TOGGLE_AUTOSTART => {
                let next = !get_autostart_enabled();
                let _ = set_autostart_enabled(next);
            }
            CMD_QUIT => unsafe {
                let _ = DestroyWindow(self.hwnd);
            },
            _ => {}
        }
    }
}

fn spawn_background_workers(
    hwnd_raw: isize,
    cadence_ms: Arc<AtomicU64>,
    live_dirty: Arc<AtomicBool>,
    overview_dirty: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) -> (mpsc::Sender<BgEvent>, mpsc::Receiver<BgEvent>, mpsc::Sender<BgRequest>) {
    let (ev_tx, ev_rx) = mpsc::channel::<BgEvent>();
    let ev_tx_ui = ev_tx.clone();
    let (req_tx, req_rx) = mpsc::channel::<BgRequest>();

    let wake_ui = move || unsafe {
        let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_WAKE_EVENTS, WPARAM(0), LPARAM(0));
    };

    // 线程 1：超高实时性原生快通道（每 180ms 检查文件事件脏标记，或按 cadence_ms 节拍扫描，纯 Rust < 10ms，0 Node 进程）
    let ev_tx_live = ev_tx.clone();
    let ld = live_dirty.clone();
    let sd_live = shutdown.clone();
    let cad_live = cadence_ms.clone();
    let wake_live = wake_ui;
    std::thread::Builder::new()
        .name("cb-live-fast".into())
        .spawn(move || {
            let mut engine = NativeLiveEngine::new();
            let mut last_scan = Instant::now() - Duration::from_secs(10);
            while !sd_live.load(Ordering::Acquire) {
                let dirty = ld.swap(false, Ordering::AcqRel);
                let interval_ms = cad_live.load(Ordering::Relaxed).clamp(250, 5000);
                let due = if dirty {
                    last_scan.elapsed() >= Duration::from_millis(180)
                } else {
                    last_scan.elapsed() >= Duration::from_millis(interval_ms)
                };
                if due {
                    let block = engine.collect();
                    last_scan = Instant::now();
                    let _ = ev_tx_live.send(BgEvent::LiveUpdate(block));
                    wake_live();
                }
                std::thread::sleep(Duration::from_millis(60));
            }
        })
        .ok();

    // 线程 2：零常驻内存慢通道（按需短生命周期调用 CLI 刷新权威总账 & 在线价格刷新，跑完 Node 立刻退出归零）
    let sd_slow = shutdown;
    let od = overview_dirty;
    let wake_slow = wake_ui;
    std::thread::Builder::new()
        .name("cb-overview-slow".into())
        .spawn(move || {
            let mut current_period = Period::Today;
            let mut last_fetch = Instant::now() - Duration::from_secs(60);
            // 启动 600ms 后后台静默同步一次权威今日数据（首帧已由本地缓存秒开呈现）
            let mut initial_pending = true;
            // 自动检测更新状态机：
            // 1. 冷启延迟 12 秒首检；
            // 2. 启动/网络异常采用 1m -> 5m -> 15m 有限退避重试；
            // 3. 成功后记录墙钟时间戳，常规每 6 小时检查一次；
            // 4. 休眠唤醒（WM_POWERBROADCAST）若距上次成功检查 >= 2 小时，延迟 20 秒静默补检。
            let mut next_update_at = Instant::now() + Duration::from_secs(12);
            let mut consecutive_update_failures: u32 = 0;
            let mut last_update_success_ms: i64 = load_updater_state().last_check_at_ms;

            let record_update_success = |last_ms: &mut i64| {
                let now = now_epoch_ms();
                *last_ms = now;
                let mut st = load_updater_state();
                st.last_check_at_ms = now;
                save_updater_state(&st);
            };

            while !sd_slow.load(Ordering::Acquire) {
                match req_rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(BgRequest::Shutdown) => break,
                    Ok(BgRequest::RefreshPricing) => {
                        let res = run_pricing_refresh();
                        let _ = ev_tx.send(BgEvent::PricingDone(res));
                        wake_slow();
                    }
                    Ok(BgRequest::CheckUpdate { manual }) => {
                        let status = check_for_update();
                        if matches!(status, UpdateStatus::Available { .. } | UpdateStatus::UpToDate) {
                            consecutive_update_failures = 0;
                            record_update_success(&mut last_update_success_ms);
                            next_update_at = Instant::now() + Duration::from_secs(next_auto_update_delay_secs(0));
                        }
                        let _ = ev_tx.send(BgEvent::UpdateCheckDone { manual, status });
                        wake_slow();
                    }
                    Ok(BgRequest::SystemResumed) => {
                        let elapsed_wall_ms = now_epoch_ms().saturating_sub(last_update_success_ms);
                        if last_update_success_ms == 0 || elapsed_wall_ms >= 2 * 3600 * 1000 {
                            let soon = Instant::now() + Duration::from_secs(20);
                            if soon < next_update_at {
                                next_update_at = soon;
                            }
                        }
                    }
                    Ok(BgRequest::InstallUpdate { version, url, sha256, size }) => {
                        let ev_prog = ev_tx.clone();
                        let ver_prog = version.clone();
                        let wake_prog = wake_slow;
                        let dl = download_and_verify_installer(
                            &version,
                            &url,
                            &sha256,
                            size,
                            move |percent| {
                                let _ = ev_prog.send(BgEvent::UpdateProgress {
                                    version: ver_prog.clone(),
                                    percent,
                                });
                                wake_prog();
                            },
                        );
                        let res = dl.and_then(|path| launch_installer_autoupdate(&path));
                        let _ = ev_tx.send(BgEvent::UpdateInstallDone {
                            version,
                            result: res,
                        });
                        wake_slow();
                    }
                    Ok(BgRequest::FetchOverview { period, force }) => {
                        current_period = period;
                        if force || last_fetch.elapsed() >= Duration::from_secs(3) {
                            let res = fetch_overview_oneshot(period);
                            last_fetch = Instant::now();
                            od.store(false, Ordering::Release);
                            let _ = ev_tx.send(BgEvent::OverviewUpdate { period, result: res });
                            wake_slow();
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let dirty = od.load(Ordering::Acquire);
                        let should_sync = if initial_pending {
                            initial_pending = false;
                            true
                        } else {
                            // 仅在检测到真实会话文件写入时才防抖 5 秒同步一次，空闲时 0 外部进程启动！
                            dirty && last_fetch.elapsed() >= Duration::from_secs(5)
                        };
                        if should_sync {
                            od.store(false, Ordering::Release);
                            let res = fetch_overview_oneshot(current_period);
                            last_fetch = Instant::now();
                            let _ = ev_tx.send(BgEvent::OverviewUpdate {
                                period: current_period,
                                result: res,
                            });
                            wake_slow();
                        }

                        // 后台自动版本检查（首次延迟 12 秒；断网按 1m/5m/15m 退避重试；成功后每 6 小时巡检；唤醒自动补检）
                        if Instant::now() >= next_update_at {
                            let settings = load_updater_settings();
                            if settings.auto_check && settings.feed_url.is_some() {
                                let status = check_for_update();
                                if matches!(status, UpdateStatus::Error(_)) {
                                    consecutive_update_failures = consecutive_update_failures.saturating_add(1);
                                } else {
                                    consecutive_update_failures = 0;
                                    record_update_success(&mut last_update_success_ms);
                                }
                                let delay_secs = next_auto_update_delay_secs(consecutive_update_failures);
                                next_update_at = Instant::now() + Duration::from_secs(delay_secs);
                                let _ = ev_tx.send(BgEvent::UpdateCheckDone {
                                    manual: false,
                                    status,
                                });
                                wake_slow();
                            } else {
                                next_update_at = Instant::now() + Duration::from_secs(6 * 3600);
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok();

    (ev_tx_ui, ev_rx, req_tx)
}

pub fn run_native_widget_loop(just_updated: bool) -> Result<(), String> {
    unsafe {
        let hinstance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class_name = to_wide("CodeBurnLiveNativeWidgetClass");
        let wnd_class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            hIcon: load_embedded_icon(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        if RegisterClassExW(&wnd_class) == 0 {
            return Err("RegisterClassExW 失败".into());
        }

        let wa = get_work_area_for_point(1920, 400);
        let init_x = wa.x + wa.width - 76;
        let init_y = wa.y + (wa.height - 260) / 2;

        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            PCWSTR(class_name.as_ptr()),
            PCWSTR(to_wide("CodeBurn Live").as_ptr()),
            WS_POPUP,
            init_x,
            init_y,
            48,
            176,
            None,
            None,
            hinstance,
            None,
        )
        .map_err(|e| format!("CreateWindowExW 失败: {e}"))?;

        let dpi = GetDpiForWindow(hwnd);
        let dpi_scale = if dpi >= 96 { dpi as f32 / 96.0 } else { 1.0 };
        let pill_pw = (PILL_W * dpi_scale).round() as i32;
        let pill_ph = (PILL_H * dpi_scale).round() as i32;
        let snapped = snap_bounds_to_work_area_edge(
            Bounds {
                x: wa.x + wa.width - pill_pw - EDGE_SNAP_MARGIN,
                y: wa.y + (wa.height - pill_ph) / 2,
                width: pill_pw,
                height: pill_ph,
            },
            wa,
            EDGE_SNAP_THRESHOLD,
            EDGE_SNAP_MARGIN,
        );

        let renderer = NativeRenderer::new().map_err(|e| format!("初始化 Direct2D 失败: {e}"))?;
        let live_dirty = Arc::new(AtomicBool::new(true));
        let overview_dirty = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let cadence_ms = Arc::new(AtomicU64::new(500));

        let watcher = start_session_watchers(live_dirty.clone(), overview_dirty.clone());
        let (bg_tx, bg_rx, bg_req_tx) = spawn_background_workers(
            hwnd.0 as isize,
            cadence_ms.clone(),
            live_dirty,
            overview_dirty,
            shutdown.clone(),
        );

        // 启动零延迟加载本地缓存，第 1 帧直接显示真实统计数字
        let initial_overview = load_instant_cache_overview(Period::Today).unwrap_or_default();
        let has_initial = initial_overview.calls > 0 || initial_overview.cost > 0.0;

        let state = Box::new(WidgetAppState {
            hwnd,
            dpi_scale,
            always_on_top: true,
            tray: Some(SystemTray::new(hwnd)),
            renderer,
            blitter: LayeredBlitter::new(),
            pixel_buf: Vec::with_capacity(64 * 1024),
            pill_pos: (snapped.x, snapped.y),
            win_pos: (snapped.x, snapped.y),
            anchor_dip: (0.0, 0.0),
            morph: MorphState::Collapsed,
            morph_started: Instant::now(),
            morph_progress: 0.0,
            dragging: false,
            drag_moved: false,
            drag_start_cursor: POINT::default(),
            drag_start_win: (snapped.x, snapped.y),
            hold_open: false,
            update_hold_open: false,
            enter_ticks: 0,
            leave_ticks: 0,
            hovered_action: HitAction::None,
            period: Period::Today,
            cadence_ms,
            sort_by: SortMetric::Calls,
            overview: initial_overview,
            live_sessions: Vec::new(),
            active_providers: Vec::new(),
            featured_provider: None,
            last_activity_by_provider: HashMap::new(),
            last_switch_at: Instant::now(),
            carousel_pos: 0.0,
            carousel_target: 0.0,
            carousel_vel: 0.0,
            last_auto_rotate_at: Instant::now(),
            prev_ranks: HashMap::new(),
            prev_calls: HashMap::new(),
            bumped_models: HashSet::new(),
            rank_ups: HashSet::new(),
            highlight_until: None,
            demo_mode: DemoMode::None,
            syncing: true,
            loading: !has_initial,
            refreshing_pricing: false,
            opening_web: false,
            pricing_notice: None,
            update_status: UpdateStatus::Idle,
            update_notice: None,
            error_msg: None,
            harness_scroll: 0.0,
            model_scroll: 0.0,
            open_dropdown: OpenDropdown::None,
            aura: AuraSimState::new(now_epoch_ms() as u64 ^ 0xA5A5_5A5A),
            last_frame_at: Instant::now(),
            anim_timer_active: false,
            needs_repaint: true,
            bg_tx,
            bg_rx,
            bg_req_tx,
            web_launcher: WebDashboardLauncher::new(),
            _watcher_keepalive: watcher,
            shutdown_flag: shutdown,
        });

        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        // 渲染首帧并展示悬浮胶囊
        (*state_ptr).paint_now();
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            snapped.x,
            snapped.y,
            pill_pw,
            pill_ph,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        // 40ms 轻量悬停检测定时器（与原 Electron 版一致）
        SetTimer(hwnd, TIMER_HOVER, 40, None);
        if just_updated {
            if let Some(tray) = &(*state_ptr).tray {
                tray.show_balloon(
                    "更新完成",
                    &format!("CodeBurn Live 已成功升级至 v{APP_VERSION}！"),
                );
            }
            let _ = std::fs::remove_dir_all(std::env::temp_dir().join("CodeBurn-Update"));
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // 清理全局状态并停止后台线程与 Web 服务
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WidgetAppState;
        if !ptr.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let boxed = Box::from_raw(ptr);
            boxed.shutdown_flag.store(true, Ordering::Release);
            let _ = boxed.bg_req_tx.send(BgRequest::Shutdown);
            boxed.web_launcher.stop();
        }
    }
    Ok(())
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WidgetAppState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_WAKE_EVENTS => {
            st.drain_bg_events();
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if wparam.0 == PBT_APMRESUMEAUTOMATIC || wparam.0 == PBT_APMRESUMESUSPEND {
                let _ = st.bg_req_tx.send(BgRequest::SystemResumed);
            }
            LRESULT(1)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_FRAME => st.step_frame_and_paint(),
                TIMER_HOVER => {
                    st.tick_hover();
                    st.tick_auto_carousel();
                    st.drain_bg_events();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            match ev {
                WM_LBUTTONUP => {
                    st.begin_expand();
                    let _ = SetForegroundWindow(hwnd);
                }
                WM_RBUTTONUP => {
                    st.hold_open = true;
                    let expanded = matches!(st.morph, MorphState::Expanded | MorphState::Expanding);
                    let autostart = get_autostart_enabled();
                    if let Some(cmd) = st.tray.as_ref().and_then(|t| {
                        t.show_context_menu(
                            expanded,
                            st.always_on_top,
                            autostart,
                            st.refreshing_pricing,
                            &st.update_status,
                        )
                    }) {
                        st.handle_tray_command(cmd);
                    }
                    st.hold_open = false;
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let cursor_id = match st.hovered_action {
                HitAction::PeriodSelect
                | HitAction::CadenceSelect
                | HitAction::RefreshPricing
                | HitAction::ManualRefresh
                | HitAction::SortCalls
                | HitAction::SortTokens
                | HitAction::SortCost
                | HitAction::OpenWeb
                | HitAction::UpdateAction
                | HitAction::DropdownItem(_) => IDC_HAND,
                _ => IDC_ARROW,
            };
            if let Ok(hc) = LoadCursorW(None, cursor_id) {
                windows::Win32::UI::WindowsAndMessaging::SetCursor(hc);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            let lx = (lparam.0 & 0xFFFF) as i16 as f32 / st.dpi_scale;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.dpi_scale;
            if st.dragging {
                let mut pt = POINT::default();
                if GetCursorPos(&mut pt).is_ok() {
                    let dx = pt.x - st.drag_start_cursor.x;
                    let dy = pt.y - st.drag_start_cursor.y;
                    if dx.abs() > 3 || dy.abs() > 3 {
                        st.drag_moved = true;
                    }
                    let nx = st.drag_start_win.0 + dx;
                    let ny = st.drag_start_win.1 + dy;
                    if st.morph == MorphState::Collapsed {
                        st.pill_pos = (nx, ny);
                        st.win_pos = (nx, ny);
                    } else {
                        st.win_pos = (nx, ny);
                        st.pill_pos = (
                            nx + (st.anchor_dip.0 * st.dpi_scale).round() as i32,
                            ny + (st.anchor_dip.1 * st.dpi_scale).round() as i32,
                        );
                    }
                    st.paint_now();
                }
                return LRESULT(0);
            }
            if st.morph == MorphState::Expanded {
                let act = st.renderer.hit_map.hit_test(lx, ly);
                if act != st.hovered_action {
                    st.hovered_action = act;
                    st.needs_repaint = true;
                    if !st.anim_timer_active {
                        st.paint_now();
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let lx = (lparam.0 & 0xFFFF) as i16 as f32 / st.dpi_scale;
            let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.dpi_scale;
            let action = if st.morph == MorphState::Expanded {
                st.renderer.hit_map.hit_test(lx, ly)
            } else {
                HitAction::DragTitlebar
            };
            if action == HitAction::DragTitlebar {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                st.dragging = true;
                st.drag_moved = false;
                st.drag_start_cursor = pt;
                st.drag_start_win = if st.morph == MorphState::Collapsed {
                    st.pill_pos
                } else {
                    st.win_pos
                };
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.dragging {
                st.dragging = false;
                let _ = ReleaseCapture();
                if st.drag_moved {
                    // 拖拽松手后自动贴边吸附
                    let pill_pw = (PILL_W * st.dpi_scale).round() as i32;
                    let pill_ph = (PILL_H * st.dpi_scale).round() as i32;
                    let wa = get_work_area_for_point(
                        st.pill_pos.0 + pill_pw / 2,
                        st.pill_pos.1 + pill_ph / 2,
                    );
                    if st.morph == MorphState::Collapsed {
                        let snapped = snap_bounds_to_work_area_edge(
                            Bounds {
                                x: st.pill_pos.0,
                                y: st.pill_pos.1,
                                width: pill_pw,
                                height: pill_ph,
                            },
                            wa,
                            EDGE_SNAP_THRESHOLD,
                            EDGE_SNAP_MARGIN,
                        );
                        st.pill_pos = (snapped.x, snapped.y);
                        st.win_pos = st.pill_pos;
                    } else {
                        let ew = (PANEL_W * st.dpi_scale).round() as i32;
                        let eh = (PANEL_H * st.dpi_scale).round() as i32;
                        let snapped = snap_bounds_to_work_area_edge(
                            Bounds {
                                x: st.win_pos.0,
                                y: st.win_pos.1,
                                width: ew,
                                height: eh,
                            },
                            wa,
                            EDGE_SNAP_THRESHOLD,
                            EDGE_SNAP_MARGIN,
                        );
                        st.win_pos = (snapped.x, snapped.y);
                        // 同步更新胶囊锚点至靠屏幕边缘侧
                        let near_right =
                            (wa.x + wa.width) - (snapped.x + ew) < snapped.x - wa.x;
                        let px = if near_right {
                            snapped.x + ew - pill_pw
                        } else {
                            snapped.x
                        };
                        let min_py = wa.y + EDGE_SNAP_MARGIN;
                        let max_py = (wa.y + wa.height - pill_ph - EDGE_SNAP_MARGIN).max(min_py);
                        let py = snapped.y.clamp(min_py, max_py);
                        st.pill_pos = (px, py);
                        st.anchor_dip = (
                            (px - snapped.x) as f32 / st.dpi_scale,
                            (py - snapped.y) as f32 / st.dpi_scale,
                        );
                    }
                    st.paint_now();
                } else if st.morph == MorphState::Collapsed {
                    // 轻点胶囊直接展开
                    st.begin_expand();
                }
                return LRESULT(0);
            }

            if st.morph == MorphState::Expanded {
                let lx = (lparam.0 & 0xFFFF) as i16 as f32 / st.dpi_scale;
                let ly = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.dpi_scale;
                match st.renderer.hit_map.hit_test(lx, ly) {
                    HitAction::PeriodSelect => st.toggle_dropdown(OpenDropdown::Period),
                    HitAction::CadenceSelect => st.toggle_dropdown(OpenDropdown::Cadence),
                    HitAction::DropdownItem(idx) => st.select_dropdown_item(idx),
                    HitAction::DropdownDismiss => {
                        st.open_dropdown = OpenDropdown::None;
                        st.hovered_action = HitAction::None;
                        st.paint_now();
                    }
                    HitAction::DropdownBody => {}
                    HitAction::RefreshPricing => {
                        if !st.refreshing_pricing {
                            st.refreshing_pricing = true;
                            let _ = st.bg_req_tx.send(BgRequest::RefreshPricing);
                            st.paint_now();
                        }
                    }
                    HitAction::ManualRefresh => {
                        st.trigger_overview_fetch(true);
                        st.paint_now();
                    }
                    HitAction::SortCalls => {
                        st.sort_by = SortMetric::Calls;
                        st.model_scroll = 0.0;
                        st.paint_now();
                    }
                    HitAction::SortTokens => {
                        st.sort_by = SortMetric::Tokens;
                        st.model_scroll = 0.0;
                        st.paint_now();
                    }
                    HitAction::SortCost => {
                        st.sort_by = SortMetric::Cost;
                        st.model_scroll = 0.0;
                        st.paint_now();
                    }
                    HitAction::OpenWeb => {
                        st.opening_web = true;
                        st.paint_now();
                        st.web_launcher.open_async();
                        st.opening_web = false;
                    }
                    HitAction::UpdateAction => {
                        st.trigger_check_or_install_update();
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            // 右键悬浮窗本身也直接弹出托盘功能菜单，操作更顺手
            st.open_dropdown = OpenDropdown::None;
            st.hold_open = true;
            let expanded = matches!(st.morph, MorphState::Expanded | MorphState::Expanding);
            let autostart = get_autostart_enabled();
            if let Some(cmd) = st.tray.as_ref().and_then(|t| {
                t.show_context_menu(
                    expanded,
                    st.always_on_top,
                    autostart,
                    st.refreshing_pricing,
                    &st.update_status,
                )
            }) {
                st.handle_tray_command(cmd);
            }
            st.hold_open = false;
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if st.morph == MorphState::Expanded {
                if st.open_dropdown != OpenDropdown::None {
                    st.open_dropdown = OpenDropdown::None;
                    st.paint_now();
                    return LRESULT(0);
                }
                let delta = ((wparam.0 >> 16) as i16) as f32;
                let step = -delta / 120.0 * 38.0;
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let lx = (pt.x - st.win_pos.0) as f32 / st.dpi_scale;
                let ly = (pt.y - st.win_pos.1) as f32 / st.dpi_scale;
                if st.renderer.hit_map.harness_area.contains(lx, ly) {
                    st.harness_scroll = (st.harness_scroll + step)
                        .clamp(0.0, st.renderer.hit_map.harness_max_scroll);
                } else {
                    st.model_scroll =
                        (st.model_scroll + step).clamp(0.0, st.renderer.hit_map.model_max_scroll);
                }
                st.paint_now();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi >= 96 {
                st.dpi_scale = new_dpi as f32 / 96.0;
                let suggested = *(lparam.0 as *const RECT);
                st.win_pos = (suggested.left, suggested.top);
                if st.morph == MorphState::Collapsed {
                    st.pill_pos = st.win_pos;
                }
                st.paint_now();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_FRAME);
            let _ = KillTimer(hwnd, TIMER_HOVER);
            st.tray = None;
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
