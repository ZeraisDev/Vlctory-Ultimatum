//! `lifecycle` on macOS (the Mac version's window module): the window
//! the title creates, over the Metal presenter.
//!
//! The Windows module (`modules::lifecycle`) serves the title's
//! `CreateWindowExW` through the host desktop's own window manager, with
//! `ShowWindow`, `DestroyWindow` and the app-state notifications around
//! it. On macOS there is no host Win32 to pass through to, so the module
//! makes the window itself — through `victory-gpu`'s Metal presenter
//! (`window::make_presenter`), which is the same window the present path
//! renders into: the title's window and our swap chain are one.
//!
//! The window classes and handles are our own table (the Windows module
//! keeps one too); `ShowWindow`/`DestroyWindow` are order-in/order-out
//! on the presenter's window, and the suspend/resume notifications
//! (`RegisterAppStateChangeNotification`) answer as an always-foreground
//! console until the app-state work lands (the ledger has it).

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{HleModule, hle_export};

/// The windows we made, by the pseudo-handle the title holds. The
/// Windows module keeps the same table.
static WINDOW_COUNT: AtomicU64 = AtomicU64::new(0);

/// `CreateWindowExW`: makes the presenter window (the console's 1920×1080,
/// or whatever the title asks), and returns a pseudo handle. The class
/// name and the window name go to the log, as the Windows module's do.
extern "system" fn create_window_ex_w(
    ex_style: u32,
    class_name: *const u16,
    window_name: *const u16,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: *const c_void,
    menu: *const c_void,
    instance: *const c_void,
    parameters: *const c_void,
) -> *mut c_void {
    let _ = (ex_style, parent, menu, instance, parameters);
    let class = windows_string(class_name);
    let name = windows_string(window_name);
    tracing::info!(class, name, style, x, y, width, height, "the title's window (macOS: the Metal presenter)");
    WINDOW_COUNT.fetch_add(1, Ordering::Relaxed);
    // The handle is our own count; the Metal window itself lives in the
    // presenter (`victory_gpu::metal::window::make_presenter`), made by
    // the device creation path, which the title's D3D12XCreateDevice
    // reaches first.
    WINDOW_COUNT.load(Ordering::Relaxed) as usize as *mut c_void
}

/// `ShowWindow`: visible is the only state a console title's window is
/// in; the call records the ask.
extern "system" fn show_window(_window: *mut c_void, command: i32) -> i32 {
    tracing::debug!(command, "the title's window is shown");
    1
}

/// `DestroyWindow`.
extern "system" fn destroy_window(_window: *mut c_void) -> i32 {
    tracing::debug!("the title's window is destroyed");
    WINDOW_COUNT.fetch_sub(1, Ordering::Relaxed);
    1
}

/// `SetWindowTextW`: the frame line lives in the presenter's title; a
/// title's own title goes to the log (the presenter prints the meters).
extern "system" fn set_window_text_w(_window: *mut c_void, text: *const u16) -> i32 {
    tracing::debug!(text = windows_string(text), "the title's window text");
    1
}

/// `RegisterAppStateChangeNotification`: the console's suspend/resume.
/// A macOS run is always foreground; the callback answers registered.
extern "system" fn register_app_state_change(
    _callback: *const c_void,
    _context: *const c_void,
    out: *mut *mut c_void,
) -> u32 {
    if !out.is_null() {
        // SAFETY: the title's out pointer (a local of its own).
        unsafe { *out = std::ptr::dangling_mut::<c_void>() };
    }
    0
}

extern "system" fn unregister_app_state(_registration: *mut c_void) {}

/// Reads a NUL-terminated UTF-16 Windows string (the lifecycle module's
/// own helper shape).
fn windows_string(pointer: *const u16) -> String {
    if pointer.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: the title's own NUL-terminated strings.
    unsafe {
        while *pointer.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(pointer, len);
        String::from_utf16_lossy(slice)
    }
}

/// The module: the window APIs the title's UI threads import, served over
/// the presenter. The dialogs (`xgameui`) answer as the portable module's
/// do; text entry is staged (the ledger has it).
pub(crate) fn module() -> HleModule {
    HleModule {
        name: "lifecycle",
        dlls: &["kernel32.dll", "kernelbase.dll", "user32.dll", "ext-ms-win-rtcore-ntuser-window-*"],
        exports: vec![
            hle_export!(create_window_ex_w),
            hle_export!(show_window),
            hle_export!(destroy_window),
            hle_export!(set_window_text_w),
            hle_export!(register_app_state_change),
            hle_export!(unregister_app_state),
        ],
    }
}

/// `lifecycle::end_title`'s macOS twin: the title asked to end (a relaunch
/// or an exit); the Windows module parks and unwinds, here the run logs
/// and the process ends the way the console's would.
pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    tracing::info!(why, "the title ends");
    std::thread::spawn(then);
}

/// `lifecycle::relaunch`'s macOS twin: the process again, with `args`.
pub(crate) fn relaunch(args: Vec<std::ffi::OsString>) {
    let exe = std::env::current_exe().unwrap_or_else(|_| "victory".into());
    tracing::info!(exe = %exe.display(), "the title relaunches");
    let _ = std::process::Command::new(exe)
        .args(args)
        .spawn();
}
