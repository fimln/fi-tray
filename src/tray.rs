use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, GetSystemMetrics, HICON, IMAGE_ICON,
    LR_DEFAULTCOLOR, LoadImageW, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, SM_CXSMICON, SM_CYSMICON,
    SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP,
};
use windows::core::{PCWSTR, w};

use crate::startup::Language;

pub const MSG_TRAY: u32 = WM_APP + 50;
pub const CMD_TOGGLE: usize = 1001;
pub const CMD_NO_SLEEP: usize = 1002;
pub const CMD_STARTUP: usize = 1003;
pub const CMD_LANGUAGE: usize = 1004;
pub const CMD_EXIT: usize = 1005;

const TRAY_ICON_ID: u32 = 1;

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    is_added: bool,
}

impl TrayIcon {
    pub fn new(hwnd: HWND) -> Self {
        let icon = load_embedded_icon();
        let mut tray = Self {
            hwnd,
            icon,
            is_added: false,
        };
        tray.add("fi-tray");
        tray
    }

    pub fn add(&mut self, tip: &str) {
        let mut data = self.base_data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = MSG_TRAY;
        data.hIcon = self.icon;
        write_tip(&mut data.szTip, tip);
        // SAFETY: `data` is initialized with cbSize, valid HWND, and live HICON.
        self.is_added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool();
    }

    pub fn set_tooltip(&self, tip: &str) {
        if !self.is_added {
            return;
        }
        let mut data = self.base_data();
        data.uFlags = NIF_TIP;
        write_tip(&mut data.szTip, tip);
        // SAFETY: `data` references the active tray icon on this HWND.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    fn base_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.is_added {
            let data = self.base_data();
            // SAFETY: Removes the tray icon previously added for this HWND.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            }
        }
        if !self.icon.is_invalid() {
            // SAFETY: Releases the owned HICON loaded by LoadImageW.
            unsafe {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

pub fn show_context_menu(
    hwnd: HWND,
    is_monitor_visible: bool,
    is_no_sleep: bool,
    is_startup_enabled: bool,
    language: Language,
) -> usize {
    let (toggle_lbl, no_sleep_lbl, startup_lbl, lang_lbl, exit_lbl) = match language {
        Language::Indonesian => (
            w!("Tampilkan Taskbar Monitor"),
            w!("Aktifkan No-Sleep"),
            w!("Jalankan otomatis ketika startup"),
            w!("Switch to English"),
            w!("Keluar"),
        ),
        Language::English => (
            w!("Show Taskbar Monitor"),
            w!("Enable No-Sleep"),
            w!("Start with Windows"),
            w!("Ganti ke Bahasa Indonesia"),
            w!("Exit"),
        ),
    };

    // SAFETY: All menu handles, static UTF-16 labels, and stack POINT are valid on this UI thread.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        let vis_check = if is_monitor_visible { MF_CHECKED } else { MF_UNCHECKED };
        let no_sleep_check = if is_no_sleep { MF_CHECKED } else { MF_UNCHECKED };
        let startup_check = if is_startup_enabled { MF_CHECKED } else { MF_UNCHECKED };
        let _ = AppendMenuW(menu, MF_STRING | vis_check, CMD_TOGGLE, toggle_lbl);
        let _ = AppendMenuW(menu, MF_STRING | no_sleep_check, CMD_NO_SLEEP, no_sleep_lbl);
        let _ = AppendMenuW(menu, MF_STRING | startup_check, CMD_STARTUP, startup_lbl);
        let _ = AppendMenuW(menu, MF_STRING, CMD_LANGUAGE, lang_lbl);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, exit_lbl);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        )
        .0 as usize;
        let _ = DestroyMenu(menu);
        cmd
    }
}

fn write_tip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (slot, ch) in dst.iter_mut().take(127).zip(text.encode_utf16()) {
        *slot = ch;
    }
}

fn load_embedded_icon() -> HICON {
    // SAFETY: Resource ID 1 is embedded by build.rs; LoadImageW returns a new owned HICON.
    unsafe {
        let hinst = GetModuleHandleW(None).ok().map(Into::into);
        let cx = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy = GetSystemMetrics(SM_CYSMICON).max(16);
        LoadImageW(
            hinst,
            PCWSTR(std::ptr::without_provenance::<u16>(1)),
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }
}
