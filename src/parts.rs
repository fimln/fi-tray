// Adapted from Argus (https://github.com/Ray-lea/Argus), AGPL-3.0-or-later.
// Modified for fi-tray (2026).

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationCondition,
    IUIAutomationElement, TreeScope_Children, TreeScope_Descendants, UIA_AutomationIdPropertyId,
    UIA_ClassNamePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::Interface;

const POLL_EVERY: Duration = Duration::from_secs(2);
const TIMEOUT_MS: u32 = 1_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Parts {
    pub tray: Option<[i32; 4]>,
    pub buttons: Option<[i32; 4]>,
    pub widgets: Option<[i32; 4]>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Ask {
    content: isize,
    wake: isize,
    message: u32,
    should_quit: bool,
}

#[derive(Default)]
struct Inner {
    ask: Mutex<Ask>,
    cond: Condvar,
    read: Mutex<Option<(isize, Parts)>>,
}

#[derive(Default)]
pub struct PartsReader {
    inner: Arc<Inner>,
    is_started: bool,
}

impl PartsReader {
    pub fn watch(&mut self, content: Option<HWND>, wake: HWND, message: u32) -> Option<Parts> {
        let content_id = content.map_or(0, |h| h.0 as isize);
        {
            let mut ask = lock(&self.inner.ask);
            let next = Ask {
                content: content_id,
                wake: wake.0 as isize,
                message,
                should_quit: false,
            };
            if *ask != next {
                *ask = next;
                self.inner.cond.notify_all();
            }
        }
        if content_id != 0 && !self.is_started {
            let inner = Arc::clone(&self.inner);
            if std::thread::Builder::new()
                .name("fi-tray-uia".into())
                .spawn(move || run(&inner))
                .is_ok()
            {
                self.is_started = true;
            }
        }
        (*lock(&self.inner.read))
            .filter(|(of, _)| *of == content_id && content_id != 0)
            .map(|(_, parts)| parts)
    }

    pub fn stop(&mut self) {
        let mut ask = lock(&self.inner.ask);
        if ask.content != 0 {
            ask.content = 0;
            self.inner.cond.notify_all();
        }
    }
}

impl Drop for PartsReader {
    fn drop(&mut self) {
        lock(&self.inner.ask).should_quit = true;
        self.inner.cond.notify_all();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn run(inner: &Inner) {
    // SAFETY: Initializes COM on this dedicated background thread; paired with CoUninitialize below.
    let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let uia = Automation::new();
    let mut ask = lock(&inner.ask);
    loop {
        if ask.should_quit {
            break;
        }
        let Some(uia) = uia.as_ref().filter(|_| ask.content != 0) else {
            *lock(&inner.read) = None;
            ask = inner.cond.wait(ask).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        let current = *ask;
        drop(ask);

        let parts = uia.read_parts(current.content);
        let next = parts.map(|p| (current.content, p));
        let changed = {
            let mut slot = lock(&inner.read);
            std::mem::replace(&mut *slot, next) != next
        };
        if changed && current.wake != 0 {
            // SAFETY: Posts an app notification to the worker control HWND.
            unsafe {
                let _ = PostMessageW(Some(HWND(current.wake as _)), current.message, WPARAM(0), LPARAM(0));
            }
        }

        ask = lock(&inner.ask);
        if !ask.should_quit && ask.content == current.content {
            ask = inner
                .cond
                .wait_timeout(ask, POLL_EVERY)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
    drop(ask);
    drop(uia);
    if com_ok {
        // SAFETY: Balances the successful CoInitializeEx on this thread after all COM objects drop.
        unsafe { CoUninitialize() };
    }
}

struct Automation {
    uia: IUIAutomation,
    raw: IUIAutomationCacheRequest,
    site: IUIAutomationCondition,
    tray: IUIAutomationCondition,
    buttons: IUIAutomationCondition,
    widgets: IUIAutomationCondition,
}

impl Automation {
    fn new() -> Option<Self> {
        // SAFETY: COM is initialized on this thread; all UIA COM calls are checked for errors.
        unsafe {
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            if let Ok(uia2) = uia.cast::<IUIAutomation2>() {
                let _ = uia2.SetConnectionTimeout(TIMEOUT_MS);
                let _ = uia2.SetTransactionTimeout(TIMEOUT_MS);
            }
            let raw = uia.CreateCacheRequest().ok()?;
            raw.SetTreeFilter(&uia.RawViewCondition().ok()?).ok()?;
            let id = |s: &str| uia.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from(s));
            let tray = uia
                .CreateOrCondition(&id("SystemTrayIcon").ok()?, &id("NotifyItemIcon").ok()?)
                .ok()?;
            let site = uia
                .CreatePropertyCondition(
                    UIA_ClassNamePropertyId,
                    &VARIANT::from("Windows.UI.Input.InputSite.WindowClass"),
                )
                .ok()?;
            Some(Self {
                buttons: id("TaskbarFrameRepeater").ok()?,
                widgets: id("WidgetsButton").ok()?,
                uia,
                raw,
                site,
                tray,
            })
        }
    }

    fn read_parts(&self, content: isize) -> Option<Parts> {
        // SAFETY: UIA queries Explorer's content HWND with bounded timeouts configured in `new`.
        unsafe {
            let root = self.uia.ElementFromHandle(HWND(content as _)).ok()?;
            let site = root.FindFirstBuildCache(TreeScope_Children, &self.site, &self.raw).ok();
            let tray_el = site
                .and_then(|s| s.FindFirstBuildCache(TreeScope_Children, &self.tray, &self.raw).ok())
                .or_else(|| {
                    root.FindFirstBuildCache(TreeScope_Descendants, &self.tray, &self.raw)
                        .ok()
                });
            let buttons_el = root
                .FindFirstBuildCache(TreeScope_Descendants, &self.buttons, &self.raw)
                .ok();
            let widgets_el = buttons_el
                .as_ref()
                .and_then(|b| b.FindFirstBuildCache(TreeScope_Children, &self.widgets, &self.raw).ok())
                .or_else(|| {
                    root.FindFirstBuildCache(TreeScope_Descendants, &self.widgets, &self.raw)
                        .ok()
                });

            let tray = elem_rect(tray_el.as_ref());
            let mut buttons = elem_rect(buttons_el.as_ref());
            let widgets = elem_rect(widgets_el.as_ref());

            if let (Some([_, _, b_right, _]), Some([t_left, _, _, _])) = (buttons, tray)
                && b_right > t_left
            {
                buttons = None;
            }

            Some(Parts { tray, buttons, widgets })
        }
    }
}

fn elem_rect(el: Option<&IUIAutomationElement>) -> Option<[i32; 4]> {
    // SAFETY: Valid UIA element reference; returns an error if the element went away.
    let r: RECT = unsafe { el?.CurrentBoundingRectangle() }.ok()?;
    if r.right > r.left && r.bottom > r.top {
        Some([r.left, r.top, r.right, r.bottom])
    } else {
        None
    }
}
