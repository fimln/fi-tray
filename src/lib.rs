mod draw;
mod metrics;
mod parts;
mod startup;
mod taskbar;
mod tray;

use std::cell::RefCell;
use std::process::ExitCode;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::metrics::{MetricsSampler, Snapshot};
use crate::startup::Language;
use crate::taskbar::TaskbarMonitor;
use crate::tray::{CMD_EXIT, CMD_LANGUAGE, CMD_NO_SLEEP, CMD_STARTUP, CMD_TOGGLE, MSG_TRAY, TrayIcon};

const MAIN_CLASS: PCWSTR = w!("FiTrayMainWindow");
const TIMER_SAMPLE: usize = 1;
const SAMPLE_INTERVAL_MS: u32 = 1000;

struct AppState {
    tray: TrayIcon,
    monitor: Option<TaskbarMonitor>,
    sampler: MetricsSampler,
    latest: Snapshot,
    last_tooltip: String,
    language: Language,
    is_no_sleep: bool,
    taskbar_created_msg: u32,
}

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

impl AppState {
    fn update_tooltip(&mut self) {
        let tip = self
            .latest
            .tooltip(self.language == Language::English, self.is_no_sleep);
        if tip != self.last_tooltip {
            self.tray.set_tooltip(&tip);
            self.last_tooltip = tip;
        }
    }
}

pub fn run() -> ExitCode {
    // SAFETY: Sets PerMonitorV2 DPI awareness before creating any windows.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // SAFETY: Creates a named local mutex held until process exit for single-instance enforcement.
    let _guard = unsafe { CreateMutexW(None, false, w!("Local\\fi-tray-single-instance")) };
    // SAFETY: Reads the thread-local Win32 error set by CreateMutexW above.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return ExitCode::SUCCESS;
    }

    // SAFETY: Null module name returns the current executable's HMODULE.
    let hinst = unsafe { GetModuleHandleW(None) }.map(Into::into).unwrap_or_default();

    let wc = WNDCLASSW {
        lpfnWndProc: Some(main_wndproc),
        hInstance: hinst,
        lpszClassName: MAIN_CLASS,
        ..Default::default()
    };
    // SAFETY: Registers MAIN_CLASS with static name and window proc.
    unsafe {
        RegisterClassW(&wc);
    }

    // SAFETY: Creates the hidden main message window owned by this thread.
    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            MAIN_CLASS,
            w!("fi-tray"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst),
            None,
        )
    }) else {
        return ExitCode::FAILURE;
    };

    // SAFETY: Static NUL-terminated UTF-16 message name.
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let tray = TrayIcon::new(hwnd);
    let monitor = TaskbarMonitor::start(hwnd);
    let language = Language::load();
    let is_no_sleep = startup::load_no_sleep() && set_no_sleep(true);

    APP.with(|cell| {
        *cell.borrow_mut() = Some(AppState {
            tray,
            monitor,
            sampler: MetricsSampler::new(),
            latest: Snapshot::default(),
            last_tooltip: String::new(),
            language,
            is_no_sleep,
            taskbar_created_msg,
        });
    });

    // SAFETY: `hwnd` belongs to this thread; runs the 1-second metrics sampler on the main loop.
    unsafe {
        SetTimer(Some(hwnd), TIMER_SAMPLE, SAMPLE_INTERVAL_MS, None);
    }

    // SAFETY: Standard Win32 message loop for this thread's windows.
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    let was_no_sleep = APP.with(|cell| cell.borrow_mut().take().is_some_and(|app| app.is_no_sleep));
    if was_no_sleep {
        let _ = set_no_sleep(false);
    }
    ExitCode::SUCCESS
}

unsafe extern "system" fn main_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    enum Deferred {
        None,
        OpenMenu,
    }

    let (handled, deferred) = APP.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(app) = borrow.as_mut() else {
            return (false, Deferred::None);
        };

        if msg == app.taskbar_created_msg && app.taskbar_created_msg != 0 {
            let tip = app.latest.tooltip(app.language == Language::English, app.is_no_sleep);
            app.tray.add(&tip);
            app.last_tooltip = tip;
            if let Some(m) = &app.monitor {
                m.wake();
            }
            return (true, Deferred::None);
        }

        match msg {
            WM_TIMER if wparam.0 == TIMER_SAMPLE => {
                let snap = app.sampler.sample();
                app.latest = snap;
                app.update_tooltip();
                if let Some(m) = &app.monitor {
                    m.update(snap);
                }
                (true, Deferred::None)
            }
            WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
                if let Some(m) = &app.monitor {
                    m.wake();
                }
                (true, Deferred::None)
            }
            taskbar::MSG_CONTEXT_MENU => (true, Deferred::OpenMenu),
            MSG_TRAY => {
                let event = (lparam.0 & 0xffff) as u32;
                if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                    (true, Deferred::OpenMenu)
                } else {
                    (true, Deferred::None)
                }
            }
            WM_DESTROY => {
                // SAFETY: Kills the sampler timer and signals the main message loop to terminate.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_SAMPLE);
                    PostQuitMessage(0);
                }
                (true, Deferred::None)
            }
            _ => (false, Deferred::None),
        }
    });

    // Run TrackPopupMenu outside the RefCell borrow so re-entrant Win32 messages cannot panic.
    if let Deferred::OpenMenu = deferred {
        handle_context_menu(hwnd);
    }

    if handled {
        LRESULT(0)
    } else {
        // SAFETY: Forwards unhandled messages to Win32 default window procedure.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

fn set_no_sleep(enable: bool) -> bool {
    let flags = if enable {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    // SAFETY: SetThreadExecutionState updates this thread's power execution state flags.
    unsafe { SetThreadExecutionState(flags).0 != 0 }
}

fn handle_context_menu(hwnd: HWND) {
    let (is_visible, is_no_sleep, language) = APP.with(|cell| {
        cell.borrow()
            .as_ref()
            .map_or((false, false, Language::Indonesian), |app| {
                (
                    app.monitor.as_ref().is_some_and(|m| m.is_visible()),
                    app.is_no_sleep,
                    app.language,
                )
            })
    });
    let is_startup_enabled = startup::is_enabled();
    match tray::show_context_menu(hwnd, is_visible, is_no_sleep, is_startup_enabled, language) {
        CMD_TOGGLE => {
            APP.with(|cell| {
                if let Some(app) = cell.borrow().as_ref()
                    && let Some(m) = &app.monitor
                {
                    m.set_visible(!is_visible);
                }
            });
        }
        CMD_NO_SLEEP => {
            let next = !is_no_sleep;
            if set_no_sleep(next) {
                startup::save_no_sleep(next);
                APP.with(|cell| {
                    if let Some(app) = cell.borrow_mut().as_mut() {
                        app.is_no_sleep = next;
                        app.update_tooltip();
                    }
                });
            }
        }
        CMD_STARTUP => {
            let _ = startup::toggle();
        }
        CMD_LANGUAGE => {
            APP.with(|cell| {
                if let Some(app) = cell.borrow_mut().as_mut() {
                    app.language.switch();
                    app.update_tooltip();
                }
            });
        }
        CMD_EXIT => {
            // SAFETY: Destroys the main window, triggering WM_DESTROY -> PostQuitMessage.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        _ => {}
    }
}
