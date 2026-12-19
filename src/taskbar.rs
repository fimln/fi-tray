// Taskbar integration adapted from Argus (https://github.com/Ray-lea/Argus), AGPL-3.0-or-later.
// Modified for fi-tray (2026).

use std::cell::RefCell;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::draw::{PaintScratch, Painter, RenderParams};
use crate::metrics::{RateKey, Snapshot, rate_key};
use crate::parts::{Parts, PartsReader};

const WINDOW_CLASS: PCWSTR = w!("FiTrayTaskbarMonitor");
const CTRL_CLASS: PCWSTR = w!("FiTrayTaskbarControl");

const MSG_REFRESH: u32 = WM_APP + 1;
const MSG_CLOSE: u32 = WM_APP + 2;
const TIMER_CHECK: usize = 1;
const CHECK_INTERVAL_MS: u32 = 1000;

pub const MSG_CONTEXT_MENU: u32 = WM_APP + 80;

#[derive(Clone)]
struct SharedState {
    snapshot: Snapshot,
    is_visible: bool,
}

pub struct TaskbarMonitor {
    shared: Arc<Mutex<SharedState>>,
    control_hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl TaskbarMonitor {
    pub fn start(main_hwnd: HWND) -> Option<Self> {
        let shared = Arc::new(Mutex::new(SharedState {
            snapshot: Snapshot::default(),
            is_visible: true,
        }));
        let shared_bg = Arc::clone(&shared);
        let main_raw = main_hwnd.0 as isize;
        let ready = Arc::new((Mutex::new(None::<Option<isize>>), Condvar::new()));
        let ready_bg = Arc::clone(&ready);

        let thread = std::thread::Builder::new()
            .name("fi-tray-taskbar".into())
            .spawn(move || run_worker(shared_bg, HWND(main_raw as _), ready_bg))
            .ok()?;

        let mut slot = lock(&ready.0);
        while slot.is_none() {
            slot = ready.1.wait(slot).unwrap_or_else(|e| e.into_inner());
        }
        let control_hwnd = (*slot)??;
        Some(Self {
            shared,
            control_hwnd,
            thread: Some(thread),
        })
    }

    pub fn update(&self, snapshot: Snapshot) {
        lock(&self.shared).snapshot = snapshot;
        self.wake();
    }

    pub fn set_visible(&self, is_visible: bool) {
        lock(&self.shared).is_visible = is_visible;
        self.wake();
    }

    pub fn is_visible(&self) -> bool {
        lock(&self.shared).is_visible
    }

    pub fn wake(&self) {
        if self.control_hwnd != 0 {
            // SAFETY: Posts a refresh notification to the worker thread's control HWND.
            unsafe {
                let _ = PostMessageW(Some(HWND(self.control_hwnd as _)), MSG_REFRESH, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for TaskbarMonitor {
    fn drop(&mut self) {
        if self.control_hwnd != 0 {
            // SAFETY: Signals the worker thread's message loop to exit cleanly.
            unsafe {
                let _ = PostMessageW(Some(HWND(self.control_hwnd as _)), MSG_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RenderKey {
    bar_rect: [i32; 4],
    dpi: u32,
    is_light: bool,
    room_start: i32,
    room_end: i32,
    cpu_pct: u8,
    ram_pct: u8,
    cpu_tier: u8,
    ram_tier: u8,
    rx_key: RateKey,
    tx_key: RateKey,
}

impl RenderKey {
    fn new(bar_rect: [i32; 4], dpi: u32, is_light: bool, room_start: i32, room_end: i32, snap: Snapshot) -> Self {
        let tier = |pct: f32| {
            if pct >= 90.0 {
                2
            } else if pct >= 75.0 {
                1
            } else {
                0
            }
        };
        Self {
            bar_rect,
            dpi,
            is_light,
            room_start,
            room_end,
            cpu_pct: snap.cpu_percent.round().clamp(0.0, 100.0) as u8,
            ram_pct: snap.ram_percent.round().clamp(0.0, 100.0) as u8,
            cpu_tier: tier(snap.cpu_percent),
            ram_tier: tier(snap.ram_percent),
            rx_key: rate_key(snap.rx_bytes_per_sec),
            tx_key: rate_key(snap.tx_bytes_per_sec),
        }
    }
}

struct Worker {
    shared: Arc<Mutex<SharedState>>,
    main_hwnd: HWND,
    control_hwnd: HWND,
    host: Option<HWND>,
    window: Option<HWND>,
    surface: LayeredSurface,
    painter: Option<Painter>,
    scratch: PaintScratch,
    parts: PartsReader,
    classic_shortened: Option<(HWND, i32)>,
    last_render: Option<RenderKey>,
}

thread_local! {
    static WORKER: RefCell<Option<Worker>> = const { RefCell::new(None) };
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn run_worker(shared: Arc<Mutex<SharedState>>, main_hwnd: HWND, ready: Arc<(Mutex<Option<Option<isize>>>, Condvar)>) {
    register_classes();

    // SAFETY: CTRL_CLASS is registered above; creates a message-only window owned by this thread.
    let control_hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CTRL_CLASS,
            w!("fi-tray-ctrl"),
            WINDOW_STYLE::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(module_instance()),
            None,
        )
    };
    let Ok(control_hwnd) = control_hwnd else {
        *lock(&ready.0) = Some(None);
        ready.1.notify_all();
        return;
    };

    WORKER.with(|cell| {
        *cell.borrow_mut() = Some(Worker {
            shared,
            main_hwnd,
            control_hwnd,
            host: None,
            window: None,
            surface: LayeredSurface::default(),
            painter: Painter::new(),
            scratch: PaintScratch::default(),
            parts: PartsReader::default(),
            classic_shortened: None,
            last_render: None,
        });
    });

    // SAFETY: `control_hwnd` belongs to this thread.
    unsafe {
        SetTimer(Some(control_hwnd), TIMER_CHECK, CHECK_INTERVAL_MS, None);
    }
    *lock(&ready.0) = Some(Some(control_hwnd.0 as isize));
    ready.1.notify_all();

    WORKER.with(|cell| {
        if let Some(w) = cell.borrow_mut().as_mut() {
            w.refresh();
        }
    });

    // SAFETY: Standard Win32 message loop for windows owned by this thread.
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    WORKER.with(|cell| {
        if let Some(mut w) = cell.borrow_mut().take() {
            w.detach();
        }
    });
    // SAFETY: `control_hwnd` belongs to this thread and is no longer used.
    unsafe {
        let _ = DestroyWindow(control_hwnd);
    }
}

impl Worker {
    fn refresh(&mut self) {
        let state = lock(&self.shared).clone();
        if !state.is_visible {
            self.detach();
            return;
        }

        let Some(host) = find_primary_taskbar() else {
            self.detach();
            return;
        };

        if self.host != Some(host) {
            self.detach();
            self.host = Some(host);
        }

        let Some(window) = self.ensure_attached(host) else {
            return;
        };

        let Some(bar_rect @ [bar_left, bar_top, bar_right, bar_bottom]) = rect_of(host) else {
            return;
        };
        let bar_h = bar_bottom - bar_top;
        let bar_w = bar_right - bar_left;
        if bar_h <= 0 || bar_w <= 0 {
            return;
        }

        // SAFETY: `host` is a valid HWND verified above.
        let dpi = unsafe { GetDpiForWindow(host) }.max(96);
        let scale = dpi as f32 / 96.0;
        let is_light = is_taskbar_light();

        let (room_start, room_end, classic_strip) = self.compute_taskbar_room(host, bar_rect, scale);
        let max_width = (room_end - room_start).max(0);
        if max_width <= 0 {
            self.last_render = None;
            self.restore_classic();
            // SAFETY: `window` is our owned child HWND.
            unsafe {
                let _ = ShowWindow(window, SW_HIDE);
            }
            return;
        }

        let key = RenderKey::new(bar_rect, dpi, is_light, room_start, room_end, state.snapshot);
        if self.last_render.as_ref() == Some(&key) {
            return;
        }

        if self.painter.is_none() {
            self.painter = Painter::new();
        }
        let Some(painter) = self.painter.as_ref() else {
            return;
        };

        let Some(frame) = painter.render(
            state.snapshot,
            RenderParams {
                bar_height: bar_h,
                scale,
                max_width,
                is_light,
            },
            &mut self.scratch,
        ) else {
            self.last_render = None;
            self.restore_classic();
            // SAFETY: `window` is our owned child HWND.
            unsafe {
                let _ = ShowWindow(window, SW_HIDE);
            }
            return;
        };

        let frame_w = frame.width;
        let frame_h = frame.height;
        let rel_x = (room_end - frame_w).max(room_start) - bar_left;
        let rel_y = (bar_h - frame_h) / 2;

        let presented = self
            .surface
            .present(window, frame.bgra, frame_w, frame_h, POINT { x: rel_x, y: rel_y });

        if let Some((strip, full_w)) = classic_strip {
            let gap = (4.0 * scale).round() as i32;
            self.shorten_classic(strip, (full_w - frame_w - gap).max(0));
        } else {
            self.restore_classic();
        }

        if presented {
            self.last_render = Some(key);
            // SAFETY: Raises our owned child HWND to top of taskbar z-order without stealing focus.
            unsafe {
                let _ = SetWindowPos(
                    window,
                    Some(HWND_TOP),
                    rel_x,
                    rel_y,
                    frame_w,
                    frame_h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
                );
            }
        }
    }

    fn compute_taskbar_room(
        &mut self,
        host: HWND,
        bar_rect @ [bar_left, _, bar_right, _]: [i32; 4],
        scale: f32,
    ) -> (i32, i32, Option<(HWND, i32)>) {
        // SAFETY: Read-only Win32 child window lookups under `host`.
        let (tray_wnd, feeds, start_wnd, content) = unsafe {
            let tray = FindWindowExW(Some(host), None, w!("TrayNotifyWnd"), PCWSTR::null())
                .ok()
                .and_then(rect_of)
                .filter(|&[left, ..]| left > bar_left && left <= bar_right);

            let feeds = FindWindowExW(Some(host), None, w!("DynamicContent2"), PCWSTR::null())
                .ok()
                .filter(|w| IsWindowVisible(*w).as_bool())
                .and_then(rect_of)
                .filter(|&[left, _, right, _]| {
                    left > bar_left && right > left && tray.is_none_or(|[t_left, ..]| left < t_left)
                });

            let start = FindWindowExW(Some(host), None, w!("Start"), PCWSTR::null())
                .ok()
                .and_then(rect_of)
                .filter(|&[left, _, right, _]| left >= bar_left && right <= bar_right);

            let content = FindWindowExW(
                Some(host),
                None,
                w!("Windows.UI.Composition.DesktopWindowContentBridge"),
                PCWSTR::null(),
            )
            .ok();

            (tray, feeds, start, content)
        };

        let parts = self.parts.watch(content, self.control_hwnd, MSG_REFRESH);

        let classic_strip = if content.is_none() {
            find_classic_task_strip(host).and_then(|(rebar, strip)| {
                let [left, _, right, _] = rect_of(rebar)?;
                let w = right - left;
                (w > 0).then_some((strip, w))
            })
        } else {
            None
        };

        let (start, end) = compute_room(bar_rect, tray_wnd, feeds, start_wnd, parts, scale);
        (start, end, classic_strip)
    }

    fn shorten_classic(&mut self, strip: HWND, target_width: i32) {
        let Some([left, top, right, bottom]) = rect_of(strip) else {
            return;
        };
        let cur_w = right - left;
        let cur_h = bottom - top;
        if self.classic_shortened.is_none() {
            self.classic_shortened = Some((strip, cur_w));
        }
        if cur_w != target_width && target_width > 0 {
            // SAFETY: Resizes classic MSTaskSwWClass without moving or activating it.
            unsafe {
                let _ = SetWindowPos(
                    strip,
                    None,
                    0,
                    0,
                    target_width,
                    cur_h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn restore_classic(&mut self) {
        if let Some((strip, orig_w)) = self.classic_shortened.take()
            && let Some([_, top, _, bottom]) = rect_of(strip)
        {
            let cur_h = bottom - top;
            // SAFETY: Restores the original width of classic MSTaskSwWClass.
            unsafe {
                let _ = SetWindowPos(
                    strip,
                    None,
                    0,
                    0,
                    orig_w,
                    cur_h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    fn ensure_attached(&mut self, host: HWND) -> Option<HWND> {
        if let Some(w) = self.window.filter(|&h| {
            // SAFETY: Checks whether our previously created HWND is still valid.
            unsafe { IsWindow(Some(h)) }.as_bool()
        }) {
            return Some(w);
        }
        // SAFETY: WINDOW_CLASS is registered; creates a layered child window under `host`.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOPARENTNOTIFY,
                WINDOW_CLASS,
                w!("fi-tray"),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(host),
                None,
                Some(module_instance()),
                None,
            )
        }
        .ok()?;
        // Detach thread input from Explorer's taskbar thread immediately so we never block taskbar input.
        untie_input(host);
        self.window = Some(window);
        Some(window)
    }

    fn detach(&mut self) {
        self.last_render = None;
        self.restore_classic();
        self.parts.stop();
        if let Some(w) = self.window.take() {
            // SAFETY: Destroys our owned child HWND on its creating thread.
            unsafe {
                let _ = DestroyWindow(w);
            }
        }
        self.surface.release();
        self.host = None;
    }
}

fn compute_room(
    [bar_left, _, bar_right, _]: [i32; 4],
    tray_wnd: Option<[i32; 4]>,
    feeds: Option<[i32; 4]>,
    start_wnd: Option<[i32; 4]>,
    parts: Option<Parts>,
    scale: f32,
) -> (i32, i32) {
    let gap = (4.0 * scale).round() as i32;

    let tray_win_left = tray_wnd.map(|[left, ..]| left);
    let tray_uia_left = parts
        .and_then(|p| p.tray)
        .filter(|&[left, _, right, _]| left > bar_left && right <= bar_right)
        .map(|[left, ..]| left);

    let tray_left = match (tray_win_left, tray_uia_left) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) => a,
        (None, Some(b)) => b,
        (None, None) => bar_right - (160.0 * scale).round() as i32,
    };

    let mut end = feeds.map_or(tray_left, |[f_left, ..]| f_left.min(tray_left)) - gap;
    let mut start = start_wnd.map_or(bar_left + gap, |[_, _, s_right, _]| s_right + gap);

    if let Some([_, _, b_right, _]) = parts.and_then(|p| p.buttons)
        && b_right > bar_left
        && b_right < end
    {
        start = start.max(b_right + gap);
    }

    if let Some([w_left, _, w_right, _]) = parts.and_then(|p| p.widgets)
        && w_left >= start
        && w_right <= tray_left
    {
        end = end.min(w_left - gap);
    }

    (start, end)
}

fn find_classic_task_strip(host: HWND) -> Option<(HWND, HWND)> {
    // SAFETY: Read-only child window queries for classic taskbar controls.
    unsafe {
        let rebar = FindWindowExW(Some(host), None, w!("ReBarWindow32"), PCWSTR::null()).ok()?;
        let strip = FindWindowExW(Some(rebar), None, w!("MSTaskSwWClass"), PCWSTR::null()).ok()?;
        Some((rebar, strip))
    }
}

fn untie_input(host: HWND) {
    // SAFETY: Detaches input queues between this worker thread and Explorer's taskbar thread.
    unsafe {
        let ours = GetCurrentThreadId();
        let theirs = GetWindowThreadProcessId(host, None);
        if theirs != 0 && theirs != ours {
            let _ = AttachThreadInput(ours, theirs, false);
        }
    }
}

fn find_primary_taskbar() -> Option<HWND> {
    // SAFETY: Read-only shell window query.
    unsafe {
        let hwnd = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok()?;
        IsWindowVisible(hwnd).as_bool().then_some(hwnd)
    }
}

fn rect_of(hwnd: HWND) -> Option<[i32; 4]> {
    let mut r = RECT::default();
    // SAFETY: `r` is a valid writable RECT.
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some([r.left, r.top, r.right, r.bottom])
}

pub fn is_taskbar_light() -> bool {
    let mut light = 0u32;
    let mut bytes = 4u32;
    // SAFETY: `light` is a 4-byte writable buffer; registry names are static NUL-terminated UTF-16.
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&mut bytes),
        );
    }
    light != 0
}

fn module_instance() -> HINSTANCE {
    // SAFETY: Null module name returns the current executable's HMODULE.
    unsafe { GetModuleHandleW(None) }.map(Into::into).unwrap_or_default()
}

fn register_classes() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: Registers window classes once using static class names and window procs.
        unsafe {
            let hinst = module_instance();
            let ctrl = WNDCLASSW {
                lpfnWndProc: Some(ctrl_wndproc),
                hInstance: hinst,
                lpszClassName: CTRL_CLASS,
                ..Default::default()
            };
            RegisterClassW(&ctrl);

            let monitor = WNDCLASSW {
                lpfnWndProc: Some(monitor_wndproc),
                hInstance: hinst,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: WINDOW_CLASS,
                ..Default::default()
            };
            RegisterClassW(&monitor);
        }
    });
}

unsafe extern "system" fn ctrl_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        MSG_REFRESH | WM_TIMER => {
            WORKER.with(|cell| {
                if let Some(w) = cell.borrow_mut().as_mut() {
                    w.refresh();
                }
            });
            LRESULT(0)
        }
        MSG_CLOSE => {
            // SAFETY: Kills this thread's timer and posts WM_QUIT to exit its message loop.
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_CHECK);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // SAFETY: Forwards unhandled messages to Win32 default window procedure.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn monitor_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_RBUTTONUP => {
            WORKER.with(|cell| {
                if let Some(w) = cell.borrow().as_ref() {
                    // SAFETY: Posts context menu request to the main UI thread HWND.
                    unsafe {
                        let _ = PostMessageW(Some(w.main_hwnd), MSG_CONTEXT_MENU, WPARAM(0), LPARAM(0));
                    }
                }
            });
            LRESULT(0)
        }
        // SAFETY: Forwards unhandled messages to Win32 default window procedure.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

struct LayeredSurface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl Default for LayeredSurface {
    fn default() -> Self {
        Self {
            dc: HDC::default(),
            bitmap: HBITMAP::default(),
            old: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
            width: 0,
            height: 0,
        }
    }
}

impl Drop for LayeredSurface {
    fn drop(&mut self) {
        self.release();
    }
}

impl LayeredSurface {
    fn release(&mut self) {
        // SAFETY: Restores previous GDI object and frees owned DIB bitmap and memory DC.
        unsafe {
            if !self.dc.is_invalid() {
                if !self.bitmap.is_invalid() {
                    SelectObject(self.dc, self.old);
                    let _ = DeleteObject(self.bitmap.into());
                }
                let _ = DeleteDC(self.dc);
            }
        }
        self.dc = HDC::default();
        self.bitmap = HBITMAP::default();
        self.old = HGDIOBJ::default();
        self.bits = std::ptr::null_mut();
        self.width = 0;
        self.height = 0;
    }

    fn present(&mut self, window: HWND, image: &[u8], width: i32, height: i32, at: POINT) -> bool {
        if width <= 0 || height <= 0 || image.len() != (width * height * 4) as usize {
            return false;
        }
        // SAFETY: Allocates/reuses a 32-bit top-down DIB sized to `width * height * 4` bytes,
        // copies `image` into it, and presents it via UpdateLayeredWindow.
        unsafe {
            if self.dc.is_invalid() || self.bits.is_null() || self.width != width || self.height != height {
                self.release();
                let mem_dc = CreateCompatibleDC(None);
                if mem_dc.is_invalid() {
                    return false;
                }
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width,
                        biHeight: -height,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let Ok(bitmap) = CreateDIBSection(Some(mem_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                    let _ = DeleteDC(mem_dc);
                    return false;
                };
                if bits.is_null() {
                    let _ = DeleteObject(bitmap.into());
                    let _ = DeleteDC(mem_dc);
                    return false;
                }
                let old = SelectObject(mem_dc, bitmap.into());
                self.dc = mem_dc;
                self.bitmap = bitmap;
                self.old = old;
                self.bits = bits.cast::<u8>();
                self.width = width;
                self.height = height;
            }
            std::ptr::copy_nonoverlapping(image.as_ptr(), self.bits, image.len());
            let size = SIZE { cx: width, cy: height };
            let origin = POINT::default();
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let screen = GetDC(None);
            let ok = UpdateLayeredWindow(
                window,
                Some(screen),
                Some(&at),
                Some(&size),
                Some(self.dc),
                Some(&origin),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok();
            ReleaseDC(None, screen);
            ok
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layered_child_window_attaches_and_presents() -> Result<(), Box<dyn std::error::Error>> {
        register_classes();
        let Some(host) = find_primary_taskbar() else {
            return Ok(());
        };
        let [_, bar_top, _, bar_bottom] = rect_of(host).ok_or("bar_rect")?;
        // SAFETY: `host` is a valid Shell_TrayWnd HWND.
        let dpi = unsafe { GetDpiForWindow(host) }.max(96);
        // SAFETY: Creates a temporary layered child window for testing and destroys it below.
        let win = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOPARENTNOTIFY,
                WINDOW_CLASS,
                w!("fi-tray-test"),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(host),
                None,
                Some(module_instance()),
                None,
            )
        }?;
        untie_input(host);

        let painter = Painter::new().ok_or("DirectWrite painter")?;
        let mut scratch = PaintScratch::default();
        let frame = painter
            .render(
                Snapshot::default(),
                RenderParams {
                    bar_height: bar_bottom - bar_top,
                    scale: dpi as f32 / 96.0,
                    max_width: 0,
                    is_light: is_taskbar_light(),
                },
                &mut scratch,
            )
            .ok_or("rendered frame")?;
        let mut surface = LayeredSurface::default();
        let presented = surface.present(win, frame.bgra, frame.width, frame.height, POINT { x: 0, y: 0 });
        // SAFETY: Destroys the temporary test window created above.
        unsafe {
            let _ = DestroyWindow(win);
        }
        assert!(presented);
        Ok(())
    }

    #[test]
    fn room_avoids_buttons_widgets_and_feeds() {
        let bar = [0, 1552, 2560, 1600];
        let tray = Some([2100, 1552, 2560, 1600]);
        let parts = Some(Parts {
            tray: Some([2080, 1552, 2560, 1600]),
            buttons: Some([900, 1552, 1600, 1600]),
            widgets: Some([1920, 1552, 2060, 1600]),
        });
        let (start, end) = compute_room(bar, tray, None, None, parts, 1.0);
        assert_eq!(start, 1604);
        assert_eq!(end, 1916);

        let feeds = Some([1850, 1552, 2090, 1600]);
        let (_, end_with_feeds) = compute_room(bar, tray, feeds, None, None, 1.0);
        assert_eq!(end_with_feeds, 1846);
    }
}
