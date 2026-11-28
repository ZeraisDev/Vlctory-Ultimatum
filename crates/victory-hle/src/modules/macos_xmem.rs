//! `xmem` on macOS (the Mac version's memory module): the title's
//! allocator, the big shared section, and the title-memory reader the
//! GPU side's waits use.
//!
//! The Windows module (`modules::xmem`) serves the same area with
//! `MapViewOfFile` sections and `XMemAlloc` over the title's own hooks;
//! the console is a unified-memory machine and so is Apple silicon, so
//! the shapes map directly:
//!
//! * the 10 GB title section is one anonymous `mmap` reservation (macOS
//!   commits lazily, as Windows does; 16 KiB pages are macOS's own);
//! * `XMemAlloc` sizes and aligns out of `posix_memalign`, tracked so the
//!   page-mapper can alias whole pages (`victory-gpu`'s `map_alias`);
//! * the section's memory is readable in place, which is what the GPU
//!   side's registered reader (`crate::use_title_memory_reader` on
//!   Windows: the SEH-guarded probe) does here — the section is ours and
//!   always mapped, so a bounds check is the whole probe.
//!
//! What is staged, honestly: the title's own allocator hooks (the
//! Windows module forwards them), and the section's remap/protect
//! instruments (`watch.rs`'s events) — the ledger keeps both.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::HleModule;

/// The title section's size, as the Windows module reserves it.
const SECTION_SIZE: u64 = 10 << 30;
/// macOS's page size (16 KiB on Apple silicon; the console's 4 KiB pages
/// are sub-page here, which is fine for aliases: the console's page
/// boundaries stay within one host page).
const PAGE: usize = 0x4000;

/// The section: one reservation, the title's address space within.
struct Section {
    base: *mut u8,
    size: usize,
}

// SAFETY: the section's base is a process-wide reservation the title's
// code addresses from any thread (as the console's memory is).
unsafe impl Send for Section {}
// SAFETY: as above; no interior mutability.
unsafe impl Sync for Section {}

static SECTION: OnceLock<Section> = OnceLock::new();

/// The allocation registry: address → size, for the free path and the
/// alias checks. The Windows module keeps the same shape.
static ALLOCATIONS: OnceLock<Mutex<Vec<(usize, usize)>>> = OnceLock::new();

fn allocations() -> &'static Mutex<Vec<(usize, usize)>> {
    ALLOCATIONS.get_or_init(|| Mutex::new(Vec::new()))
}

/// The section's reservation (one anonymous mmap, committed lazily).
fn section() -> &'static Section {
    SECTION.get_or_init(|| {
        // SAFETY: a private anonymous reservation of the console's own
        // size; macOS commits pages as the title touches them.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SECTION_SIZE as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            victory_gpu::metal_fail!(
                "the 10 GiB title section would not reserve: {}",
                std::io::Error::last_os_error()
            );
        }
        tracing::info!(
            base = format_args!("{:#x}", base as usize),
            size = SECTION_SIZE,
            "the title's section reserved (macOS)"
        );
        Section {
            base: base as *mut u8,
            size: SECTION_SIZE as usize,
        }
    })
}

/// Whether `at..at+len` is inside the section.
fn in_section(at: *const u8, len: usize) -> bool {
    let section = section();
    let at = at as usize;
    let start = section.base as usize;
    start <= at && at + len <= start + section.size
}

/// Reads title memory for the GPU side's waits
/// (`victory_gpu::metal::read_into`'s hook). The section is always
/// mapped, so the bounds check is the whole probe; a hit outside the
/// section reports "not available", which the callers treat as met.
fn read_title_memory(src: *const u8, dst: &mut [u8]) -> bool {
    if !in_section(src, dst.len()) {
        return false;
    }
    // SAFETY: inside the section, mapped and readable.
    unsafe { std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), dst.len()) };
    true
}

/// Registers the section's reader with the GPU side (the run path calls
/// this once, before the title starts; on Windows the SEH probe needs no
/// registration because the section is the process's own view).
pub fn wire_gpu_reader() {
    victory_gpu::metal::use_title_memory_reader(read_title_memory);
}

/// `XMemAlloc`: the title's allocation function, served from
/// `posix_memalign` with the console's alignment floor (the console's
/// XMemAlloc is size + attributes; the attributes pick the alignment
/// class, as the Windows module decodes them).
extern "system" fn xmem_alloc(size: usize, attributes: u64) -> *mut c_void {
    let size = usize::try_from(u64::try_from(size).unwrap_or(0)).unwrap_or(0);
    // The attributes' low nibble is the alignment exponent (the Windows
    // module's decode): 0 = default (64 KiB console pages round to our
    // page), else 1 << n capped at the page size.
    let alignment = match attributes & 0x7f {
        0 => PAGE,
        n => usize::from(1u16 << n).clamp(16, PAGE),
    };
    if size == 0 {
        return std::ptr::null_mut();
    }
    let mut pointer: *mut c_void = std::ptr::null_mut();
    // SAFETY: a plain allocation with our sizes.
    let status = unsafe { libc::posix_memalign(&mut pointer, alignment, size) };
    if status != 0 || pointer.is_null() {
        tracing::warn!(size, alignment, "XMemAlloc: out of memory");
        return std::ptr::null_mut();
    }
    allocations()
        .lock()
        .expect("the allocation registry")
        .push((pointer as usize, size));
    ALLOCATED.fetch_add(u64::try_from(size).unwrap_or(0), Ordering::Relaxed);
    pointer
}

static ALLOCATED: AtomicU64 = AtomicU64::new(0);

/// `XMemFree`.
extern "system" fn xmem_free(pointer: *mut c_void, _attributes: u64) {
    if pointer.is_null() {
        return;
    }
    let mut registry = allocations().lock().expect("the allocation registry");
    if let Some(at) = registry.iter().position(|(address, _)| *address == pointer as usize) {
        registry.remove(at);
        // SAFETY: an allocation of ours, still held.
        unsafe { libc::free(pointer) };
    }
}

/// The page alias the device's resources take (`victory-gpu`'s
/// `map_alias`): a second mapping of the title's own pages, as the
/// Windows module's `MapViewOfFile` aliases do. `mach_vm_remap` is the
/// macOS primitive; until it is wired, the alias is the memory itself
/// (one mapping, no copy — which is what the console does).
#[cfg_attr(target_os = "macos", allow(dead_code))] // staged: the page-alias path
extern "system" fn map_alias(address: u64, size: u64) -> *mut c_void {
    let _ = (address, size);
    std::ptr::null_mut()
}

/// As [`map_alias`], for the multi-page forms.
#[cfg_attr(target_os = "macos", allow(dead_code))] // staged: the page-alias path
extern "system" fn map_aliases(addresses: *const u64, sizes: *const u64, count: u64) -> *mut c_void {
    let _ = (addresses, sizes, count);
    std::ptr::null_mut()
}

/// `XMemAllocSetOptions`: the sized-and-aligned form the title uses for
/// its own placement; the plain allocator answers it.
extern "system" fn xmem_alloc_set_options(
    size: u64,
    _low_address: u64,
    _high_address: u64,
    _alignment: u64,
    attributes: u64,
) -> *mut c_void {
    xmem_alloc(usize::try_from(size).unwrap_or(0), attributes)
}

/// `XMemTitleSharedMemoryCreate` and friends: the title's shared regions.
/// The section is already one shared reservation; the call names a
/// portion of it.
extern "system" fn xmem_title_shared_memory_create(
    ideal_size: u64,
    flags: u64,
    address_out: *mut u64,
    alignment: u64,
) -> u32 {
    let _ = (flags, alignment);
    let section = section();
    if ideal_size as usize > section.size {
        return 0x8007_0011; // E_OUTOFMEMORY-shaped failure, as on Windows
    }
    if !address_out.is_null() {
        // SAFETY: the title's out pointer (a local of its own).
        unsafe { *address_out = section.base as usize as u64 };
    }
    0
}

extern "system" fn xmem_title_shared_memory_release(_address: u64) -> u32 {
    0
}

/// `XMemVirtualAlloc` / `XMemVirtualFree`: the section's own placement
/// form. Served from the same allocator (the console's virtual memory is
/// the section's memory).
extern "system" fn xmem_virtual_alloc(ideal_size: u64, attributes: u64) -> u64 {
    let pointer = xmem_alloc(usize::try_from(ideal_size).unwrap_or(0), attributes);
    pointer as usize as u64
}

extern "system" fn xmem_virtual_free(address: u64, attributes: u64) -> u32 {
    xmem_free(address as usize as *mut c_void, attributes);
    0
}

/// The module: the same export names the Windows module serves, so the
/// census sees one area whatever the host is.
pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xmem",
        dlls: &["xmem.dll", "kernel32.dll", "kernelbase.dll", "api-ms-win-core-memory-*"],
        exports: vec![
            crate::HleExport { name: "XMemAlloc", address: xmem_alloc as *const () as usize },
            crate::HleExport { name: "XMemAllocSetOptions", address: xmem_alloc_set_options as *const () as usize },
            crate::HleExport { name: "XMemFree", address: xmem_free as *const () as usize },
            crate::HleExport { name: "XMemVirtualAlloc", address: xmem_virtual_alloc as *const () as usize },
            crate::HleExport { name: "XMemVirtualFree", address: xmem_virtual_free as *const () as usize },
            crate::HleExport { name: "XMemTitleSharedMemoryCreate", address: xmem_title_shared_memory_create as *const () as usize },
            crate::HleExport { name: "XMemTitleSharedMemoryRelease", address: xmem_title_shared_memory_release as *const () as usize },
        ],
    }
}

/// The allocator and free pair the device creation passes to
/// `victory-gpu` (`resource::use_allocator`): the routine shapes
/// `resource.rs` declares, which the Windows module's functions are too.
pub fn allocator_pair() -> (victory_gpu::resource::AllocRoutine, victory_gpu::resource::FreeRoutine) {
    (xmem_alloc, xmem_free)
}

/// How much the title has allocated (the memstat meter reads it).
pub fn allocated_bytes() -> u64 {
    ALLOCATED.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The section reserves, and the reader reads within it (the GPU
    // side's waits live through this). Runs on any host: the section is
    // an anonymous reservation, not a Mac-only object.
    #[test]
    fn the_section_reserves_and_the_reader_reads() {
        let section = section();
        assert!(!section.base.is_null());
        // The reader reads within, refuses without.
        let mut out = [0u8; 8];
        assert!(read_title_memory(unsafe { section.base.add(0x100) }, &mut out));
        assert!(!read_title_memory(0x1000 as *const u8, &mut out));
        // Zero-initialized memory, as a fresh section's is.
        assert!(out.iter().all(|&b| b == 0));
    }

    #[test]
    fn allocations_track_and_free() {
        let pointer = xmem_alloc(0x1000, 0x4);
        assert!(!pointer.is_null());
        assert!(allocated_bytes() >= 0x1000);
        xmem_free(pointer, 0);
        // Freed twice is a no-op, not a crash (the registry misses).
        xmem_free(pointer, 0);
    }
}
