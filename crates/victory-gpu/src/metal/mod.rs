//! The macOS host: D3D12.X on Metal (the Mac version of this fork).
//!
//! The Windows tree runs the title's D3D12.X on host D3D12
//! ([`crate::host`], which only compiles for Windows). Here the same role
//! is played by Apple's Metal: the host device, the command queue, the
//! window with its swap chain ([`CAMetalLayer`]), buffers and textures,
//! pipelines built from Metal Shading Language, fences and present.
//!
//! Why Metal and not the Windows tree through a translation stack: the
//! community Mac ports of the same title (MacBox and siblings) run the
//! *Windows* compatibility layer inside CrossOver, through Rosetta 2 and
//! D3DMetal — two translation layers on the way to the GPU. This module is
//! the direct path, the one Apple's Game Porting Toolkit documentation
//! points to as the goal: the console's GFX10 shaders are recompiled to
//! MSL (`victory-shader`'s `emit::metal`), and the console's D3D12.X
//! commands are encoded into Metal command buffers here, with nothing
//! Windows-shaped in between. See `docs/macos-port.md`.
//!
//! The console and Apple silicon are both unified-memory machines, which
//! the D3D12 side has to emulate with copy engines: a console resource is
//! one memory. On Metal the same holds natively — a buffer or texture in
//! `MTLStorageMode::Shared` is one memory the title's code and the GPU
//! both see, so the biggest class of copy the Windows host does does not
//! exist here.
//!
//! This module exposes the same portable instrument surface as the
//! Windows host ([`host()`], [`submissions()`], [`now_ms()`], [`retire()`],
//! [`name()`], [`fail()`], [`on_failure()`]…), so the emulated-object
//! layer can be wired to it the way it is wired to D3D12 on Windows; the
//! call sites that reach the host through these free functions have their
//! `cfg(windows)` arms widened as that work proceeds, and
//! `ATTRIBUTION.md`'s backlog and `docs/macos-port.md` keep the ledger.
//!
//! Switches (`victory config` shows the resolved values):
//!
//! * `VICTORY_METAL_ADAPTER` — which Metal device: its index, its name, or
//!   `low-power` / `headless` to filter like the D3D12 adapter switch does.
//! * `VICTORY_METAL_SCALE` — the drawable's size, as a factor of the
//!   window's point size (default 1.0; the panel and readouts are points,
//!   not pixels).
//! * `VICTORY_METAL_FRAMEBUFFER_ONLY=1` — `framebufferOnly` drawables.
//!   Faster present; the picture may not be read back (captures,
//!   screenshots go without).
//! * `VICTORY_METAL_VALIDATE` — sets Metal's validation environment
//!   variables before the first command buffer
//!   (`METAL_DEVICE_WRAPPER_TYPE`, `METAL_SHADER_VALIDATION`,
//!   `METAL_API_VALIDATION_MODE`), like `VICTORY_D3D12_DEBUG` does.

#[cfg(target_os = "macos")]
mod device;
#[cfg(target_os = "macos")]
mod exec;
#[cfg(target_os = "macos")]
mod pipelines;
#[cfg(target_os = "macos")]
mod queue;
#[cfg(target_os = "macos")]
mod resources;
#[cfg(target_os = "macos")]
mod window;

#[cfg(target_os = "macos")]
pub use device::Device;
#[cfg(target_os = "macos")]
pub use exec::{Command, Stream};
#[cfg(target_os = "macos")]
pub use pipelines::Pipelines;
#[cfg(target_os = "macos")]
pub use queue::{Fence, Queue};
#[cfg(target_os = "macos")]
pub use resources::{Buffer, Texture};
#[cfg(target_os = "macos")]
pub use window::{Window, make_presenter};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// The report a host failure goes through, before the process ends: the
/// crash log on macOS, as on Windows (`victory_loader::log_crash`).
pub fn on_failure(report: fn(&str) -> !) {
    REPORTER.get_or_init(|| report);
}

static REPORTER: OnceLock<fn(&str) -> !> = OnceLock::new();

/// A GPU-side failure ends the run as a crash, through the reporter the
/// app registered at start.
#[macro_export]
macro_rules! metal_fail {
    ($($arg:tt)*) => {
        $crate::metal::fail_inner(std::format_args!($($arg)*))
    };
}

/// [`metal_fail!`]'s body, one level of macro so the panic site stays the
/// caller's (`panic!` prints the caller's location).
pub fn fail_inner(what: std::fmt::Arguments) -> ! {
    let text = what.to_string();
    tracing::error!("{text}");
    if let Some(report) = REPORTER.get() {
        report(&text);
    }
    panic!("{text}")
}

/// The host: one Metal device, one command queue, and the presenter.
///
/// As with the Windows host, there is at most one; it is made on first
/// use and never dropped. The title's device creation (through
/// `victory-hle`'s `d3d12x`) and the run path both reach it here.
pub struct Host {
    pub device: Device,
    pub queue: Queue,
    pub pipelines: Pipelines,
    presenter: Mutex<Option<Window>>,
    started: Instant,
    /// Command buffers handed to the GPU since the start.
    submitted: AtomicU64,
    /// Command buffers the GPU has finished since the start.
    completed: AtomicU64,
    /// How many are still on the card (the Windows host's in-flight
    /// submissions, for the frame meters and the residency work).
    in_flight: AtomicU64,
}

static HOST: OnceLock<Option<Host>> = OnceLock::new();

/// The host, made on first use (device, queue, pipeline cache); returns
/// `None` when Metal has no device for us (a headless box, or a Mac
/// without Apple silicon Metal support). The answer is decided once, so
/// callers see the same host or the same absence for the whole run.
pub fn host() -> Option<&'static Host> {
    HOST.get_or_init(|| {
        let device = Device::acquire()?;
        let name = device.name();
        let unified = device.unified();
        tracing::info!(%name, unified, "Metal host device");
        Some(Host {
            queue: Queue::new(&device),
            device,
            pipelines: Pipelines::default(),
            presenter: Mutex::new(None),
            started: Instant::now(),
            submitted: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            in_flight: AtomicU64::new(0),
        })
    })
    .as_ref()
}

impl Host {
    /// Counts a command buffer handed to the GPU.
    pub(crate) fn counted_submit(&self) {
        self.submitted.fetch_add(1, Ordering::Relaxed);
        self.in_flight.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a command buffer the GPU finished.
    pub(crate) fn counted_complete(&self) {
        self.completed.fetch_add(1, Ordering::Relaxed);
        self.in_flight.fetch_add(1, Ordering::Relaxed);
    }

    /// The presenter lock, for the present path (`window::present`).
    pub(crate) fn presenter(&self) -> &'static Mutex<Option<Window>> {
        // SAFETY: the host is a process-global (it is held in `HOST` and
        // never dropped), so re-lending it as `&'static` is sound.
        let static_host: &'static Host = unsafe { &*(std::ptr::from_ref(self)) };
        &static_host.presenter
    }
}

/// `(submitted, completed)` since the start, as the frame meters read.
pub fn submissions() -> (u64, u64) {
    let Some(host) = host() else {
        return (0, 0);
    };
    (
        host.submitted.load(Ordering::Relaxed),
        host.completed.load(Ordering::Relaxed),
    )
}

/// How many command buffers are on the card now.
pub fn submissions_in_flight() -> u64 {
    let Some(host) = host() else {
        return 0;
    };
    host.in_flight.load(Ordering::Relaxed)
}

/// Milliseconds since the host was made (the meters' zero).
pub fn now_ms() -> u64 {
    let Some(host) = host() else {
        return 0;
    };
    host.started.elapsed().as_millis() as u64
}

/// Whole seconds since the host was made (the per-second lines).
pub fn coarse_ms() -> u64 {
    now_ms() / 1000 * 1000
}

/// A monotonic moment, for [`long_ago`]: milliseconds since the start.
pub fn moment() -> u64 {
    now_ms()
}

/// Whether `moment` is older than `ms` milliseconds (or `frames` frames
/// have gone by) since: the residency timers' idleness test.
pub fn long_ago(moment: u64, ms: u64, frames: u64) -> bool {
    let _ = frames; // frame pacing lives in `crate::frame`, as on Windows
    now_ms().saturating_sub(moment) >= ms
}

/// Microseconds since the host was made.
pub fn now_us() -> u64 {
    let Some(host) = host() else {
        return 0;
    };
    host.started.elapsed().as_micros() as u64
}

/// The current thread's id, in the role `GetCurrentThreadId` plays on
/// Windows: a stable label for the logs and the meters.
pub fn thread_id() -> u32 {
    let p = format!("{:?}", std::thread::current().id());
    p.bytes().fold(0u32, |v, b| v.wrapping_mul(31).wrapping_add(u32::from(b)))
}

/// Total physical memory (`hw.memsize`), where the residency budgets
/// (cool_fox's 32 GB line) take their base.
pub fn total_physical_ram() -> Option<u64> {
    let mut size: libc::size_t = 8;
    let mut value: u64 = 0;
    // SAFETY: plain sysctlbyname with correctly sized buffers.
    let status = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr().cast(),
            (&mut value as *mut u64).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    (status == 0 && size == 8).then_some(value)
}

/// Total physical memory, where `available_physical_ram` reads it on
/// Windows: the same number, because macOS has no equivalent free-physical
/// page counter that is not guessing (page cache is reclaimable).
pub fn available_physical_ram() -> Option<u64> {
    total_physical_ram()
}

/// What the host calls an object for the logs: Metal labels, as the D3D12
/// debug layer names objects. Naming is best-effort and never fails a call.
pub fn name(object: &objc2::runtime::AnyObject, text: impl FnOnce() -> String) {
    let label = objc2_foundation::NSString::from_str(&text());
    // SAFETY: `object` is a live Metal object; `setLabel:` takes an
    // NSString and answers on every MTLObject.
    let _: () = unsafe { objc2::msg_send![object, setLabel: &*label] };
}

/// Retires an object at a safe point. Metal's ARC keeps a resource alive
/// while a command buffer it is bound into is still on the card, so
/// unlike the D3D12 host's deferred destruction list, dropping here is
/// safe and nothing is queued.
pub fn retire<T: 'static>(object: T) {
    drop(object);
}

/// As [`retire`], for resources the lists name.
pub fn retire_resource(object: Buffer) {
    drop(object);
}

/// Whether freed resources keep living for a while (the AMD eviction
/// line's switch). Metal's ARC does the same job; nothing to do here.
pub fn keep_freed() -> bool {
    false
}


/// The title-memory reader the lists' waits use (`crate::host::read_into`
/// on Windows): a hook the memory owner registers, because the title's
/// section belongs to `victory-hle`'s macOS memory module and this crate
/// cannot depend on it (the same shape `resource::use_allocator` takes).
/// Unregistered, every read reports "not available", and the waits that
/// ask treat the value as met — the safe shape.
static READ_HOOK: OnceLock<fn(*const u8, &mut [u8]) -> bool> = OnceLock::new();

/// Registers the title-memory reader (`victory-hle`'s macOS memory
/// module calls this once, before the title runs).
pub fn use_title_memory_reader(hook: fn(*const u8, &mut [u8]) -> bool) {
    let _ = READ_HOOK.set(hook);
}

/// Reads `dst.len()` bytes of title memory, if a reader is registered and
/// the address is in the section (`host::read_into`'s macOS twin).
pub(crate) fn read_into(src: *const u8, dst: &mut [u8]) -> bool {
    READ_HOOK.get().copied().is_some_and(|read| read(src, dst))
}

/// Marks the state transitions the D3D12 side tracks in heap flags. Metal
/// has no heap states; the flags come through unchanged, which is what
/// every current call site wants.
pub fn pc_state(state: u32) -> u32 {
    state
}

/// As [`pc_state`].
pub fn texture_state(state: u32) -> u32 {
    state
}

/// A running log of the last events before a failure (the Windows host's
/// trail buffer). On Metal the tracing log carries it.
pub fn trail(what: impl FnOnce() -> String) {
    tracing::debug!("{}", what());
}

/// Records the first use of a named thing, once (the switches' chatter).
pub fn first_use(name: &str) {
    tracing::debug!("first use: {name}");
}

/// Why the last removal happened (device-lost reporting). Metal reports
/// this through command buffer errors, which the exec path logs.
pub fn removal_context() -> String {
    String::new()
}

#[allow(unused)]
pub fn log_removal_context() {}

#[cfg(test)]
mod tests {
    use super::*;

    // The instruments must answer without a device (a Linux CI box has no
    // Metal, and neither does a headless Mac): zero counters, no panic.
    // These tests run wherever the crate is checked for macOS.
    #[test]
    #[cfg(target_os = "macos")]
    fn the_meters_answer_without_a_device() {
        assert_eq!(submissions(), (0, 0));
        assert_eq!(submissions_in_flight(), 0);
        assert_eq!(moment(), 0);
        assert_eq!(thread_id(), thread_id()); // stable
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn long_ago_compares_milliseconds() {
        assert!(long_ago(0, 1, 0));
        assert!(!long_ago(u64::MAX, 1, 0));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn states_pass_through() {
        assert_eq!(pc_state(0x1234), 0x1234);
        assert_eq!(texture_state(0x4321), 0x4321);
    }
}
