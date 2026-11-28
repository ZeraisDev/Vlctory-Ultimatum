//! The window and its swap chain: an `NSWindow` with a `CAMetalLayer`,
//! the frame line in the window's title, and the drawable the picture is
//! rendered into.
//!
//! The Windows host's presenter is an `IDXGISwapChain3` over an `HWND`,
//! made on a window thread of ours (`make_window`, `pump`). The Mac
//! version keeps the same shape: a window thread of ours owns the
//! `NSWindow` (AppKit's windows are not thread-safe, so the `NSWindow`
//! never leaves its thread; the rest of the run sees only the layer,
//! which is) and pumps its run loop, and a frame's picture is the layer's
//! next drawable — the exec path renders into it and calls its present,
//! as every Metal app does (`CAMetalDrawable::present` is thread-safe;
//! the layer orders the drawables).
//!
//! One caveat is real and documented: AppKit prefers its windows on the
//! process's main thread, and our main thread belongs to the run path,
//! not to a run loop. A window of ours lives on its own thread with its
//! own run loop — the shape games that embed a window on a worker thread
//! use, tolerable for a window with no menus. Title-owned windows (the
//! title's own `CreateWindowExW`, which `victory-hle`'s lifecycle serves
//! on macOS through this module) arrive from the title's threads and are
//! made here, on this thread, the same way.
//!
//! The window's title is the frame line, the instrument all the recorded
//! runs are read through (the Windows host prints the same line into the
//! caption): the frame count, the submissions and the meters' cadence.
//!
//! Switches: `VICTORY_METAL_SCALE` (the drawable's size, a factor of the
//! window's point size) and `VICTORY_METAL_FRAMEBUFFER_ONLY=1` (faster
//! present, no readback of the picture) — see `metal/mod.rs`.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::MainThreadOnly;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow, NSWindowStyleMask};
use objc2_foundation::{MainThreadMarker, NSDefaultRunLoopMode, NSDate, NSRunLoop, NSString};
use objc2_metal::{MTLDrawable, MTLPixelFormat, MTLTexture};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

use super::Device;

/// The window, as the rest of the run sees it: the layer (its drawables
/// are the present) and the shape the console's back buffer wants.
pub struct Window {
    layer: Layer,
    scale: f64,
    width: u32,
    height: u32,
}

/// A `CAMetalLayer` in a `Send`/`Sync` wrapper.
///
/// # Safety
/// The layer is configured here, before the window thread takes it, and
/// afterwards only `nextDrawable` is called on it from the run's threads
/// — thread-safe per CAMetalLayer's own documentation (its drawables are
/// ordered by the layer; Core Animation is built for cross-thread
/// presentation). The `NSWindow` never crosses threads, so nothing else
/// of AppKit is reached from ours.
struct Layer(Retained<CAMetalLayer>);

// SAFETY: see `Layer`'s docs — the layer's cross-thread use is
// `nextDrawable`/`present` only, which Core Animation documents as
// thread-safe; configuration happens before the handover.
unsafe impl Send for Layer {}
// SAFETY: as above; the layer has no interior state we mutate after the
// handover (`nextDrawable` is `&self`).
unsafe impl Sync for Layer {}

/// A drawable worth of the picture: what the exec path renders into, and
/// what it presents when the frame's commands are encoded.
pub struct Drawable {
    drawable: Retained<ProtocolObject<dyn CAMetalDrawable>>,
    pub texture: Retained<ProtocolObject<dyn MTLTexture>>,
}

impl Window {
    /// Makes the window (`width` x `height` points) on its own thread,
    /// with the layer on it, and returns the window once the layer is
    /// up. `width`/`height` are the console's 1920x1080 (or the title's
    /// resolution patch), in points.
    pub(crate) fn make(device: &Device, width: u32, height: u32) -> Window {
        let scale = std::env::var_os("VICTORY_METAL_SCALE")
            .and_then(|v| v.to_str().and_then(|v| v.parse().ok()))
            .unwrap_or(1.0_f64)
            .clamp(0.5, 4.0);
        let framebuffer_only = std::env::var_os("VICTORY_METAL_FRAMEBUFFER_ONLY")
            .is_some_and(|v| v == "1");

        // The layer is made here (a CAMetalLayer is thread-agnostic), the
        // NSWindow on its own thread below.
        let layer =  CAMetalLayer::new() ;
        layer.setDevice(Some(device.raw()));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(framebuffer_only);
        layer.setMaximumDrawableCount(3);
        layer.setDrawableSize(objc2_core_foundation::CGSize::new(
            f64::from(width) * scale,
            f64::from(height) * scale,
        ));
        tracing::info!(width, height, scale, framebuffer_only, "Metal layer ready");

        let layer_thread = Layer(layer.clone());
        let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ready_signal = ready.clone();
        let spawner = std::thread::Builder::new().name("victory-window".into());
        let handle = spawner
            .spawn(move || window_thread(layer_thread, width, height, ready_signal))
            .expect("the window thread");

        // Wait for the window to be up (the layer on a visible window).
        let started = std::time::Instant::now();
        while !ready.load(std::sync::atomic::Ordering::Acquire) {
            if started.elapsed() > std::time::Duration::from_secs(5) {
                crate::metal_fail!("the Metal window thread did not produce a window in 5 s");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // The thread pumps for the process's length; it never joins.
        std::mem::forget(handle);
        Window {
            layer: Layer(layer),
            scale,
            width,
            height,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The window's scale factor (the drawable's points-to-pixels).
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// The drawable's size, in pixels (the scale over the point size).
    pub fn drawable_size(&self) -> (u32, u32) {
        let s = self.layer.0.drawableSize();
        (s.width.round() as u32, s.height.round() as u32)
    }

    /// Acquires the next drawable. The layer limits the drawables in
    /// flight (`setMaximumDrawableCount(3)`), so `nextDrawable` blocks
    /// while the card is a full pipeline behind — the same back-pressure
    /// the flip-discard DXGI chain gives.
    pub fn acquire(&self) -> Drawable {
        let Some(drawable) = self.layer.0.nextDrawable() else {
            crate::metal_fail!("the Metal layer would not give a drawable");
        };
        // SAFETY: the drawable we were just given answers `texture`, and
        // the protocol keeps the texture alive with the drawable.
        let texture =  drawable.texture().clone() ;
        Drawable { drawable, texture }
    }
}

impl Clone for Window {
    fn clone(&self) -> Self {
        Window {
            layer: Layer(self.layer.0.clone()),
            scale: self.scale,
            width: self.width,
            height: self.height,
        }
    }
}

impl Device {
    /// The device is shareable across threads (`MTLDevice` is thread-safe
    /// and immutable), which the window thread needs.
    pub(crate) fn clone_ref(&self) -> Device {
        Device {
            dev: self.raw().clone(),
            unified: self.unified,
            index: self.index,
        }
    }
}

impl Drawable {
    /// Presents: the layer shows what was rendered into this drawable's
    /// texture, at the layer's next sync (`drawable.present`).
    pub fn present(&self) {
        // SAFETY: a drawable acquired from our layer; presenting it is
        // what it is for, from any thread.
         self.drawable.present() ;
    }
}

/// The window thread: makes the window on the layer, shows it, pumps the
/// run loop until the process ends, and prints the frame line once a
/// second. The `NSWindow` lives here and nowhere else.
fn window_thread(layer: Layer, width: u32, height: u32, ready: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    // SAFETY: this thread creates the window and pumps its run loop, and
    // no other NSWindow/NSApplication work happens elsewhere in the
    // process (the title's UI is HLE'd, not AppKit). The marker's
    // guarantee is ours to give: only this thread touches AppKit windows.
    let mtm = unsafe { MainThreadMarker::new_unchecked() };
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
    let rect = objc2_foundation::NSRect::new(
        objc2_foundation::NSPoint::new(80.0, 80.0),
        objc2_foundation::NSSize::new(f64::from(width), f64::from(height)),
    );
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str("VIctory"));
     window.makeKeyAndOrderFront(None) ;
    // A background window in a long run should not steal focus: the
    // accessory policy is set before any activation work happens.
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    // Put the layer on the window's content view.
    // SAFETY: the content view exists (initWithContentRect made it); its
    // layer is ours to set, and `wantsLayer` makes it the backing store.
    
    let content = window.contentView().expect("the window's content view");
    content.setLayer(Some(&layer.0));
    content.setWantsLayer(true);


    ready.store(true, std::sync::atomic::Ordering::Release);

    // The run loop pumps until the process ends. The frame line is
    // printed here, once a second, from the portable counters.
    loop {
        let started = std::time::Instant::now();
        // The D3D12 host's pump drains `GetMessageW` until told to stop;
        // here the run loop runs in short slices so the line stays fresh.
        while started.elapsed() < std::time::Duration::from_secs(1) {
            let run_loop = NSRunLoop::currentRunLoop();
            run_loop.runMode_beforeDate(
                unsafe { NSDefaultRunLoopMode },
                &NSDate::dateWithTimeIntervalSinceNow(0.05),
            );
        }
        let (submitted, completed) = super::submissions();
        let frames = crate::frame::current();
        let line = format!(
            "VIctory — Metal — {frames} frames — {submitted} submitted ({completed} done)"
        );
        window.setTitle(&NSString::from_str(&line));
    }
}

/// The present path's entry, kept beside [`Window::acquire`] for the
/// exec path's `Command::Present`.
pub fn present(drawable: &Drawable) {
    drawable.present();
}

/// Makes the run's presenter, once: device, window, layer. The run path
/// and the title's device creation both land here.
pub fn make_presenter(host: &super::Host, width: u32, height: u32) -> Window {
    let mut guard = host.presenter().lock().expect("the presenter lock");
    if let Some(window) = guard.as_ref() {
        return window.clone();
    }
    let device = host.device.clone_ref();
    let window = Window::make(&device, width, height);
    *guard = Some(window.clone());
    window
}

impl super::Host {
    /// The presenter, if the run made one.
    pub fn presenter_window(&self) -> Option<Window> {
        self.presenter()
            .lock()
            .expect("the presenter lock")
            .as_ref()
            .cloned()
    }
}
