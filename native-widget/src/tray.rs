use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, LoadImageW,
    SetForegroundWindow, TrackPopupMenuEx, HICON, IMAGE_ICON, LR_DEFAULTSIZE, MF_CHECKED,
    MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_USER,
};

use crate::types::{UpdateStatus, APP_VERSION};
use crate::win_util::to_wide;

pub const WM_TRAY_ICON: u32 = WM_USER + 101;
const TRAY_UID: u32 = 1;

pub const CMD_TOGGLE_EXPAND: u32 = 1001;
pub const CMD_OPEN_WEB: u32 = 1002;
pub const CMD_DEMO_RAMP: u32 = 1010;
pub const CMD_DEMO_LOW: u32 = 1011;
pub const CMD_DEMO_MID: u32 = 1012;
pub const CMD_DEMO_LIGHTNING: u32 = 1013;
pub const CMD_DEMO_STOP: u32 = 1014;
pub const CMD_REFRESH_PRICING: u32 = 1020;
pub const CMD_CHECK_OR_APPLY_UPDATE: u32 = 1025;
pub const CMD_SKIP_UPDATE: u32 = 1026;
pub const CMD_TOGGLE_TOPMOST: u32 = 1030;
pub const CMD_TOGGLE_AUTOSTART: u32 = 1031;
pub const CMD_QUIT: u32 = 1099;

pub struct SystemTray {
    hwnd: HWND,
    hicon: HICON,
    added: bool,
}

impl SystemTray {
    pub fn new(hwnd: HWND) -> Self {
        let hicon = load_embedded_icon();
        let mut tray = Self {
            hwnd,
            hicon,
            added: false,
        };
        tray.add();
        tray
    }

    fn make_nid(&self, tip: &str) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: self.hicon,
            ..Default::default()
        };
        let wide = to_wide(tip);
        let max_len = nid.szTip.len().saturating_sub(1);
        for (i, &c) in wide.iter().take(max_len).enumerate() {
            nid.szTip[i] = c;
        }
        nid
    }

    fn add(&mut self) {
        let tip = format!("CodeBurn Live v{APP_VERSION}");
        let nid = self.make_nid(&tip);
        unsafe {
            self.added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
        }
    }

    pub fn update_tooltip(&self, tip: &str) {
        if !self.added {
            return;
        }
        let nid = self.make_nid(tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// 发送原生 Windows 系统托盘通知气泡（非阻断，适合后台发现更新与升级完成提示）
    pub fn show_balloon(&self, title: &str, body: &str) {
        if !self.added {
            return;
        }
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_INFO,
            ..Default::default()
        };
        let title_w = to_wide(title);
        for (i, &c) in title_w
            .iter()
            .take(nid.szInfoTitle.len().saturating_sub(1))
            .enumerate()
        {
            nid.szInfoTitle[i] = c;
        }
        let body_w = to_wide(body);
        for (i, &c) in body_w
            .iter()
            .take(nid.szInfo.len().saturating_sub(1))
            .enumerate()
        {
            nid.szInfo[i] = c;
        }
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_context_menu(
        &self,
        expanded: bool,
        always_on_top: bool,
        autostart: bool,
        refreshing_pricing: bool,
        update_status: &UpdateStatus,
    ) -> Option<u32> {
        unsafe {
            let hmenu = CreatePopupMenu().ok()?;
            let demo_sub = CreatePopupMenu().ok()?;

            let append = |menu, flags, id: usize, text: &str| {
                let w = to_wide(text);
                let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
            };

            append(
                demo_sub,
                MF_STRING,
                CMD_DEMO_RAMP as usize,
                "平滑变速演示 (0 → 760 → 0 tok/s)",
            );
            append(
                demo_sub,
                MF_STRING,
                CMD_DEMO_LOW as usize,
                "低速绕圈流光 (90 tok/s · 12秒)",
            );
            append(
                demo_sub,
                MF_STRING,
                CMD_DEMO_MID as usize,
                "高速多轨流光 (340 tok/s · 12秒)",
            );
            append(
                demo_sub,
                MF_STRING,
                CMD_DEMO_LIGHTNING as usize,
                "超频裂纹闪电 (680 tok/s · 12秒)",
            );
            let _ = AppendMenuW(demo_sub, MF_SEPARATOR, 0, PCWSTR::null());
            append(demo_sub, MF_STRING, CMD_DEMO_STOP as usize, "恢复真实实时速度");

            append(
                hmenu,
                MF_STRING | MF_GRAYED,
                0,
                &format!("CodeBurn Live v{APP_VERSION} (原生极速版)"),
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            append(
                hmenu,
                MF_STRING,
                CMD_TOGGLE_EXPAND as usize,
                if expanded { "收起为悬浮胶囊" } else { "展开实时面板" },
            );
            append(hmenu, MF_STRING, CMD_OPEN_WEB as usize, "查看完整数据 (Web)");
            append(hmenu, MF_POPUP, demo_sub.0 as usize, "测试速度光效");
            append(
                hmenu,
                MF_STRING | if refreshing_pricing { MF_GRAYED } else { MF_UNCHECKED },
                CMD_REFRESH_PRICING as usize,
                if refreshing_pricing {
                    "正在更新模型价格…"
                } else {
                    "在线更新模型价格"
                },
            );
            let (upd_label, upd_gray) = match update_status {
                UpdateStatus::Available { version, .. } => {
                    (format!("发现新版本 v{version} (点击立即更新)"), false)
                }
                UpdateStatus::Checking => ("正在检查软件更新…".to_string(), true),
                UpdateStatus::Downloading { version, percent } => {
                    (format!("正在下载 v{version} ({percent}%)…"), true)
                }
                UpdateStatus::Installing { version } => {
                    (format!("正在安装 v{version}…"), true)
                }
                _ => ("检查软件更新".to_string(), false),
            };
            append(
                hmenu,
                MF_STRING | if upd_gray { MF_GRAYED } else { MF_UNCHECKED },
                CMD_CHECK_OR_APPLY_UPDATE as usize,
                &upd_label,
            );
            if let UpdateStatus::Available { version, .. } = update_status {
                append(
                    hmenu,
                    MF_STRING,
                    CMD_SKIP_UPDATE as usize,
                    &format!("跳过此版本 (v{version})"),
                );
            }
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            append(
                hmenu,
                MF_STRING | if always_on_top { MF_CHECKED } else { MF_UNCHECKED },
                CMD_TOGGLE_TOPMOST as usize,
                "始终置顶",
            );
            append(
                hmenu,
                MF_STRING | if autostart { MF_CHECKED } else { MF_UNCHECKED },
                CMD_TOGGLE_AUTOSTART as usize,
                "开机自启动",
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            append(hmenu, MF_STRING, CMD_QUIT as usize, "退出");

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenuEx(
                hmenu,
                (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_BOTTOMALIGN)
                    .0,
                pt.x,
                pt.y,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(hmenu);
            if cmd.0 > 0 { Some(cmd.0 as u32) } else { None }
        }
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        unsafe {
            if self.added {
                let nid = self.make_nid("");
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            if !self.hicon.is_invalid() {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}

pub fn load_embedded_icon() -> HICON {
    unsafe {
        if let Ok(hmod) = GetModuleHandleW(None) {
            if let Ok(h) = LoadImageW(
                hmod,
                PCWSTR(1usize as *const u16),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE,
            ) {
                if !h.is_invalid() {
                    return HICON(h.0);
                }
            }
        }
        HICON::default()
    }
}
