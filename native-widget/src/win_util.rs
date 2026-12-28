use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
    MB_YESNO, SW_SHOWNORMAL,
};

pub const EDGE_SNAP_THRESHOLD: i32 = 28;
pub const EDGE_SNAP_MARGIN: i32 = 4;

const RUN_REG_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "CodeBurn";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn get_work_area_for_point(x: i32, y: i32) -> Bounds {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            let r: RECT = info.rcWork;
            return Bounds {
                x: r.left,
                y: r.top,
                width: (r.right - r.left).max(400),
                height: (r.bottom - r.top).max(600),
            };
        }
    }
    Bounds {
        x: 0,
        y: 0,
        width: 1920,
        height: 1040,
    }
}

/// 贴边吸附算法（与 app/electron/widget.ts snapBoundsToWorkAreaEdge 完全一致）
pub fn snap_bounds_to_work_area_edge(
    bounds: Bounds,
    work_area: Bounds,
    threshold: i32,
    margin: i32,
) -> Bounds {
    let min_x = work_area.x + margin;
    let max_x = (work_area.x + work_area.width - bounds.width - margin).max(min_x);
    let min_y = work_area.y + margin;
    let max_y = (work_area.y + work_area.height - bounds.height - margin).max(min_y);

    let x = if bounds.x - work_area.x <= threshold {
        min_x
    } else if work_area.x + work_area.width - (bounds.x + bounds.width) <= threshold {
        max_x
    } else {
        bounds.x.clamp(min_x, max_x)
    };

    let y = if bounds.y - work_area.y <= threshold {
        min_y
    } else if work_area.y + work_area.height - (bounds.y + bounds.height) <= threshold {
        max_y
    } else {
        bounds.y.clamp(min_y, max_y)
    };

    Bounds {
        x,
        y,
        width: bounds.width,
        height: bounds.height,
    }
}

/// 计算从胶囊展开至完整实时面板的目标窗口矩形（靠右向左展开、靠下向上展开）
pub fn compute_expanded_bounds(collapsed: Bounds, work_area: Bounds, exp_w: i32, exp_h: i32) -> Bounds {
    let max_x = (work_area.x + work_area.width - exp_w).max(work_area.x);
    let max_y = (work_area.y + work_area.height - exp_h).max(work_area.y);

    let mut x = collapsed.x;
    if x + exp_w > work_area.x + work_area.width {
        x = collapsed.x + collapsed.width - exp_w;
    }
    x = x.clamp(work_area.x, max_x);

    let mut y = collapsed.y;
    if y + exp_h > work_area.y + work_area.height {
        y = collapsed.y + collapsed.height - exp_h;
    }
    y = y.clamp(work_area.y, max_y);

    Bounds {
        x,
        y,
        width: exp_w,
        height: exp_h,
    }
}

pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    pub fn acquire() -> Option<Self> {
        let name = to_wide("Local\\CodeBurnLiveNativeWidgetMutex");
        unsafe {
            let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return None;
            }
            Some(Self { handle })
        }
    }

    /// 升级自重启 (--updated) 专用：等待旧进程释放单实例互斥锁（最多 ~3 秒）
    pub fn acquire_with_retry(attempts: usize, delay_ms: u64) -> Option<Self> {
        for i in 0..attempts.max(1) {
            if let Some(g) = Self::acquire() {
                return Some(g);
            }
            if i + 1 < attempts {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
        }
        None
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

pub fn get_autostart_enabled() -> bool {
    let subkey = to_wide(RUN_REG_KEY);
    let value_name = to_wide(RUN_VALUE_NAME);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut size: u32 = 0;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            None,
            None,
            None,
            Some(&mut size),
        )
        .is_ok()
            && size > 2;
        let _ = RegCloseKey(hkey);
        ok
    }
}

pub fn set_autostart_enabled(enabled: bool) -> bool {
    let subkey = to_wide(RUN_REG_KEY);
    let value_name = to_wide(RUN_VALUE_NAME);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_WRITE,
            &mut hkey,
        )
        .is_err()
        {
            return get_autostart_enabled();
        }
        if enabled {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\" --widget", exe.display());
                let wide = to_wide(&cmd);
                let bytes = std::slice::from_raw_parts(
                    wide.as_ptr() as *const u8,
                    wide.len() * std::mem::size_of::<u16>(),
                );
                let _ = RegSetValueExW(hkey, PCWSTR(value_name.as_ptr()), 0, REG_SZ, Some(bytes));
            }
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
        }
        let _ = RegCloseKey(hkey);
    }
    get_autostart_enabled()
}

pub fn open_url_in_browser(url: &str) {
    let verb = to_wide("open");
    let target = to_wide(url);
    unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// 拉起已校验通过的 NSIS 安装程序（/AUTOUPDATE：跳过向导页、显示安装进度条窗口、完成后自动重启新版）
pub fn launch_installer_autoupdate(installer_path: &std::path::Path) -> Result<(), String> {
    let verb = to_wide("open");
    let target = to_wide(&installer_path.to_string_lossy());
    let params = to_wide("/AUTOUPDATE");
    unsafe {
        let res = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(target.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if (res.0 as isize) <= 32 {
            return Err(format!("启动安装程序失败 (code={})", res.0 as isize));
        }
    }
    Ok(())
}

/// 置顶信息/错误弹窗（供独立线程调用，不阻塞主 UI 帧循环）
pub fn show_info_dialog(title: &str, message: &str, is_error: bool) {
    let title_w = to_wide(title);
    let msg_w = to_wide(message);
    let flags = MB_OK
        | MB_TOPMOST
        | MB_SETFOREGROUND
        | if is_error {
            MB_ICONERROR
        } else {
            MB_ICONINFORMATION
        };
    unsafe {
        let _ = MessageBoxW(None, PCWSTR(msg_w.as_ptr()), PCWSTR(title_w.as_ptr()), flags);
    }
}

/// 置顶确认弹窗：返回用户是否点击「是」
pub fn show_confirm_dialog(title: &str, message: &str) -> bool {
    let title_w = to_wide(title);
    let msg_w = to_wide(message);
    let flags = MB_YESNO | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND;
    unsafe { MessageBoxW(None, PCWSTR(msg_w.as_ptr()), PCWSTR(title_w.as_ptr()), flags) == IDYES }
}

pub fn get_process_memory_mb() -> (f64, f64) {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut _ as *mut _,
            pmc.cb,
        )
        .is_ok()
        {
            let ws = pmc.WorkingSetSize as f64 / (1024.0 * 1024.0);
            let priv_mb = pmc.PrivateUsage as f64 / (1024.0 * 1024.0);
            return (ws, priv_mb);
        }
    }
    (0.0, 0.0)
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[allow(dead_code)]
pub fn pwstr_from_mut(buf: &mut [u16]) -> PWSTR {
    PWSTR(buf.as_mut_ptr())
}

/// 通过 Win32 ToolHelp 快照枚举当前运行中的进程可执行文件名（全小写，耗时 < 0.5ms，零子进程）
pub fn snapshot_running_process_names() -> Option<HashSet<String>> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut names = HashSet::with_capacity(128);
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                if len > 0 {
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
                    names.insert(name);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        Some(names)
    }
}

/// 判断指定 Harness 对应的客户端或 CLI 进程当前是否仍在运行
pub fn is_harness_process_running(running_exes: &HashSet<String>, provider: &str) -> bool {
    let is_installer = |p: &str| p.contains("uninstall") || p.contains("updater") || p.contains("setup");
    match provider {
        "dsh" => running_exes.iter().any(|p| {
            !is_installer(p)
                && (p == "dsh.exe"
                    || p == "deepseek-harness.exe"
                    || p.contains("deepseek harness"))
        }),
        "codex" => running_exes.iter().any(|p| p == "codex.exe" || p == "codex-app.exe"),
        "zcode" => running_exes.iter().any(|p| {
            !is_installer(p)
                && (p == "zcode.exe"
                    || p == "zcode-cli.exe"
                    || p.contains("zcode desktop")
                    || p.starts_with("zcode"))
        }),
        "kimicode" => running_exes
            .iter()
            .any(|p| p == "kimi.exe" || p == "kimi-code.exe" || p == "kimicode.exe"),
        "antigravity" => running_exes.iter().any(|p| {
            !is_installer(p)
                && (p == "antigravity.exe"
                    || p == "antigravity-cli.exe"
                    || p == "antigravity-ide.exe"
                    || p == "language_server.exe"
                    || p.starts_with("language_server_"))
        }),
        // Claude Code CLI 在 Windows npm 模式下可能运行于 node.exe 中，保守兼容避免误杀
        "claude" => running_exes
            .iter()
            .any(|p| p == "claude.exe" || p == "claude-code.exe" || p == "node.exe"),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_pill_bounds_to_screen_edges() {
        let wa = Bounds { x: 0, y: 0, width: 1920, height: 1040 };
        assert_eq!(
            snap_bounds_to_work_area_edge(
                Bounds { x: 18, y: 300, width: 48, height: 176 },
                wa,
                EDGE_SNAP_THRESHOLD,
                EDGE_SNAP_MARGIN
            ),
            Bounds { x: 4, y: 300, width: 48, height: 176 }
        );
        assert_eq!(
            snap_bounds_to_work_area_edge(
                Bounds { x: 1855, y: 850, width: 48, height: 176 },
                wa,
                EDGE_SNAP_THRESHOLD,
                EDGE_SNAP_MARGIN
            ),
            Bounds { x: 1920 - 48 - 4, y: 1040 - 176 - 4, width: 48, height: 176 }
        );
    }

    #[test]
    fn expands_leftward_when_parked_near_right_edge() {
        let wa = Bounds { x: 0, y: 0, width: 1920, height: 1040 };
        let b = compute_expanded_bounds(
            Bounds { x: 1868, y: 400, width: 48, height: 176 },
            wa,
            400,
            600,
        );
        assert_eq!(b, Bounds { x: 1516, y: 400, width: 400, height: 600 });
    }

    #[test]
    fn detects_harness_process_names_accurately() {
        let mut procs = HashSet::new();
        procs.insert("explorer.exe".to_string());
        procs.insert("codex-windows-sandbox-service.exe".to_string());
        procs.insert("uninstall deepseek harness.exe".to_string());
        assert!(!is_harness_process_running(&procs, "dsh"));
        assert!(!is_harness_process_running(&procs, "codex"));
        assert!(!is_harness_process_running(&procs, "zcode"));
        assert!(!is_harness_process_running(&procs, "kimicode"));

        procs.insert("deepseek harness.exe".to_string());
        procs.insert("codex.exe".to_string());
        procs.insert("antigravity.exe".to_string());
        assert!(is_harness_process_running(&procs, "dsh"));
        assert!(is_harness_process_running(&procs, "codex"));
        assert!(is_harness_process_running(&procs, "antigravity"));
    }
}
