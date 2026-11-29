//! The game window as screen-capture tools see it (Lossless Scaling and
//! the like, which capture a window and draw their frames over it): never
//! DXGI's exclusive full screen, and a borderless full-screen window the
//! player asks for.
//!
//! DXGI turns Alt+Enter into exclusive full screen on any window a swap
//! chain of its factory presents to, unless told not to. The presenter never
//! handled that switch (no `ResizeBuffers` for it), and a capture tool
//! cannot capture an exclusive full-screen window. So DXGI's Alt+Enter is
//! off ([`made`]), and Alt+Enter here makes the window borderless and the
//! size of its monitor, and windowed again ([`poll`]). `run --window
//! borderless` starts it borderless ([`set_borderless`]). The swap chain's
//! buffers keep the title's size: the flip model stretches them to the
//! window (a monitor that is not 16:9 shows the picture stretched).
//!
//! The window may be the title's, whose thread pumps its messages; changing
//! its style sends that thread messages and waits. So the change runs on a
//! thread of its own, never on the presenter's.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dxgi::{DXGI_MWA_NO_ALT_ENTER, IDXGIFactory1, IDXGIFactory2, IDXGISwapChain3};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, GetWindowLongPtrW, GetWindowRect, HWND_TOP, IsWindow, IsZoomed, SW_RESTORE, SWP_FRAMECHANGED,
    SWP_NOOWNERZORDER, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, ShowWindow, WS_CAPTION,
    WS_MAXIMIZE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};

/// `run --window borderless`: the window is made borderless with the swap
/// chain.
static START_BORDERLESS: AtomicBool = AtomicBool::new(false);

/// Borderless at the start (`run --window borderless`); windowed otherwise.
/// Called before the title starts.
pub fn set_borderless(on: bool) {
    START_BORDERLESS.store(on, Ordering::Relaxed);
}

/// The window's windowed style and place, while it is borderless.
#[derive(Clone, Copy)]
struct Windowed {
    style: isize,
    rect: RECT,
}

/// `Some` while borderless. Held by the thread that changes the window, so
/// a press meanwhile is not taken.
static BORDERLESS: Mutex<Option<Windowed>> = Mutex::new(None);

/// The frame's style bits a borderless window drops.
const FRAME: u32 = WS_CAPTION.0 | WS_THICKFRAME.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_MAXIMIZE.0;

/// The style of the borderless window made from a windowed `style`.
fn borderless_style(style: isize) -> isize {
    (style & !(FRAME as isize)) | (WS_POPUP.0 | WS_VISIBLE.0) as isize
}

/// The swap chain for `hwnd` was made with `factory`: DXGI's Alt+Enter
/// off, and the window borderless if the run asked for it.
pub(crate) fn made(factory: &IDXGIFactory2, swap_chain: &IDXGISwapChain3, hwnd: HWND) {
    // SAFETY: plain calls on live DXGI objects and our window. The swap
    // chain's own factory is the one DXGI asks (AMD's frame generation
    // proxy makes its swap chain with `factory`, so both are tried).
    unsafe {
        let ours = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
        let parent = swap_chain
            .GetParent::<IDXGIFactory1>()
            .and_then(|f| f.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER));
        if ours.is_err() && parent.is_err() {
            tracing::warn!(?ours, ?parent, "DXGI's Alt+Enter (exclusive full screen) could not be turned off");
        }
    }
    let borderless = START_BORDERLESS.load(Ordering::Relaxed);
    tracing::info!(
        borderless,
        "the game window: Alt+Enter switches between a window and borderless full screen (run --window borderless starts borderless)"
    );
    if borderless {
        change(hwnd, true);
    }
}

/// Each present: Alt+Enter pressed since the last one, with one of our
/// windows in front, switches `hwnd` between windowed and borderless.
pub(crate) fn poll(hwnd: HWND) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU, VK_RETURN};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    static DOWN: AtomicBool = AtomicBool::new(false);
    // SAFETY: plain key state queries.
    let down = unsafe { GetAsyncKeyState(i32::from(VK_RETURN)) < 0 && GetAsyncKeyState(i32::from(VK_MENU)) < 0 };
    if DOWN.swap(down, Ordering::Relaxed) || !down {
        return;
    }
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    if process != std::process::id() {
        return;
    }
    // A change still running: this press is not taken.
    let Ok(now) = BORDERLESS.try_lock().map(|b| b.is_some()) else { return };
    tracing::info!("Alt+Enter: the game window {}", if now { "windowed again" } else { "borderless full screen" });
    change(hwnd, !now);
}

/// Makes `hwnd` borderless or windowed again, on a thread of its own.
fn change(hwnd: HWND, borderless: bool) {
    let window = hwnd.0 as usize;
    let _ = std::thread::Builder::new().name("victory-window-mode".into()).spawn(move || {
        let hwnd = HWND(window as *mut _);
        let mut state = BORDERLESS.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: style and place changes of our process's window, checked
        // to be one still.
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                return;
            }
            match (borderless, *state) {
                (true, None) => {
                    if IsZoomed(hwnd).as_bool() {
                        let _ = ShowWindow(hwnd, SW_RESTORE);
                    }
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                    let mut rect = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut rect);
                    let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                    if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                        tracing::warn!("borderless: the window's monitor is not known; still windowed");
                        return;
                    }
                    let m = info.rcMonitor;
                    SetWindowLongPtrW(hwnd, GWL_STYLE, borderless_style(style));
                    let placed = SetWindowPos(
                        hwnd,
                        Some(HWND_TOP),
                        m.left,
                        m.top,
                        m.right - m.left,
                        m.bottom - m.top,
                        SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                    );
                    *state = Some(Windowed { style, rect });
                    tracing::info!(
                        width = m.right - m.left,
                        height = m.bottom - m.top,
                        ok = placed.is_ok(),
                        "the game window is borderless and covers its monitor"
                    );
                }
                (false, Some(windowed)) => {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, windowed.style);
                    let r = windowed.rect;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_NOZORDER | SWP_SHOWWINDOW,
                    );
                    *state = None;
                    tracing::info!("the game window is a window again");
                }
                _ => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{WS_CLIPSIBLINGS, WS_OVERLAPPEDWINDOW};

    /// A framed window loses its frame and becomes a visible pop-up; other
    /// bits stay.
    #[test]
    fn borderless_drops_the_frame_only() {
        let windowed = (WS_OVERLAPPEDWINDOW.0 | WS_VISIBLE.0 | WS_CLIPSIBLINGS.0 | WS_MAXIMIZE.0) as isize;
        let b = borderless_style(windowed) as u32;
        assert_eq!(b & FRAME, 0);
        assert_eq!(b & (WS_POPUP.0 | WS_VISIBLE.0 | WS_CLIPSIBLINGS.0), WS_POPUP.0 | WS_VISIBLE.0 | WS_CLIPSIBLINGS.0);
    }
}
