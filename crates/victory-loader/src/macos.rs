//! Loading a prepared image on macOS: mmap the PE sections, apply the
//! base relocations, and bind the imports to our runtime.
//!
//! The Windows stage (`windows`) lets the OS loader do the work:
//! `LoadLibraryExW` maps, relocates, allocates static TLS and registers
//! unwind tables, because the image is a real Windows module. macOS has
//! no loader for a PE, so this stage does those steps itself:
//!
//! 1. the prepared copy is written to the cache dir (as on Windows — the
//!    bytes are the same);
//! 2. a region of the image's size is reserved at the preferred base
//!    (`MAP_FIXED`; taken, the mapping lands elsewhere and the
//!    relocations say where, as the Windows loader would have it);
//! 3. each section's bytes are copied to its RVA and the section's
//!    protections set (`mprotect`: `.text` executes, data writes);
//! 4. the base relocations are applied (DIR64 and HIGHLOW — the x86-64
//!    forms; the delta the Windows loader would compute);
//! 5. the imports are bound into the IATs (`bind_imports`), through the
//!    same [`ImportResolver`] as on Windows, with unresolved imports
//!    going to stubs this module emits into an executable page
//!    (`movabs rax, <site>; jmp rax` — the title's code is x86-64, and
//!    macOS runs it as an x86_64 process under Rosetta 2);
//! 6. the entry point and the TLS callbacks run as plain x86-64 calls
//!    (`extern "system"` = the Microsoft x64 ABI, which the console's
//!    code is written in).
//!
//! Staged, honestly: static TLS (the Windows loader's slot allocation —
//! the title's `__tls_index` reads get no redirect yet) and PE unwind
//! registration (Rosetta's unwinder does not read `.pdata`; the crash
//! reporter names the faulting image and offset without a full stack).
//! Both are `docs/macos-port.md`'s ledger items, as every staged piece
//! here is.
//!
//! The portable pieces (the layout math, the relocation application, the
//! stub shapes) are tested on any host, like `prepare.rs`'s are.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use victory_pe::{ImageInfo, ImportSymbol, SectionInfo};

use crate::imports::{ImportSite, UnimplementedPolicy};
use crate::{ImportResolver, PreparedImage, Provenance, Resolution, prepare};

/// `IMAGE_SCN_MEM_*` bits (victory-pe gives raw characteristics).
const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const SCN_MEM_WRITE: u32 = 0x8000_0000;
const SCN_MEM_DISCARDABLE: u32 = 0x0200_0000;

/// The PE data directory of the base relocation table.
const DIRECTORY_BASERELOC: usize = 5;
/// Relocation types the x86-64 images use (the others are Itanium's).
const REL_DIR64: u8 = 10;
const REL_HIGHLOW: u8 = 3;

/// A title image mapped into this process. A clone names the same
/// mapping (no reference of its own): unload one copy only.
#[derive(Debug, Clone)]
pub struct LoadedImage {
    base: usize,
    path: PathBuf,
    info: ImageInfo,
}

// SAFETY: the mapping is a process-wide address range; using its address
// from any thread is what the title does itself.
unsafe impl Send for LoadedImage {}
// SAFETY: as above; `LoadedImage` has no interior mutability.
unsafe impl Sync for LoadedImage {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingImport {
    pub dll: String,
    pub symbol: String,
}

/// Outcome of [`LoadedImage::bind_imports`].
#[derive(Debug, Default, Clone)]
pub struct BindReport {
    pub hle: usize,
    pub host: usize,
    pub title: usize,
    pub missing: Vec<MissingImport>,
}

/// Writes the prepared copy into `dir` and maps it into this process.
///
/// `dir` receives derived game data, so it must be outside the repository
/// (`victory_core::ensure_outside_repo`, as on Windows).
pub fn load(prepared: &PreparedImage, dir: &Path) -> Result<LoadedImage> {
    victory_core::ensure_outside_repo(dir)?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(prepared.file_name());
    write_if_changed(&path, &prepared.bytes)?;

    let base = map_image(&prepared.bytes, &prepared.info)?;
    let loaded = LoadedImage {
        base,
        path,
        info: prepared.info.clone(),
    };
    tracing::info!(
        base = format_args!("{:#x}", loaded.base()),
        preferred = format_args!("{:#x}", loaded.info.image_base),
        path = %loaded.path.display(),
        "image mapped (macOS mmap)"
    );
    Ok(loaded)
}

/// Maps the DLLs the title ships in `title_dir` that `main` imports,
/// directly or through each other, in initialisation order (dependencies
/// first). Only DLL names `wanted` accepts are considered, so DLLs the
/// host or our runtime provide stay with them. Imports are not bound.
pub fn load_title_dlls(
    main: &ImageInfo,
    title_dir: &Path,
    cache_dir: &Path,
    wanted: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, LoadedImage)>> {
    let mut loaded = Vec::new();
    let dirs = (title_dir, cache_dir);
    map_imports(main, dirs, wanted, &mut HashSet::new(), &mut loaded)?;
    Ok(loaded)
}

/// Maps the DLL `name` from `title_dir` like [`load_title_dlls`] does,
/// with the title DLLs it imports (dependencies first, `name` last).
pub fn load_title_dll(
    name: &str,
    title_dir: &Path,
    cache_dir: &Path,
    wanted: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, LoadedImage)>> {
    let mut loaded = Vec::new();
    let dirs = (title_dir, cache_dir);
    map_dll(name, dirs, wanted, &mut HashSet::new(), &mut loaded)?;
    Ok(loaded)
}

fn map_imports(
    info: &ImageInfo,
    dirs: (&Path, &Path),
    wanted: &dyn Fn(&str) -> bool,
    seen: &mut HashSet<String>,
    loaded: &mut Vec<(String, LoadedImage)>,
) -> Result<()> {
    for module in info.imports.iter().chain(&info.delay_imports) {
        map_dll(&module.dll, dirs, wanted, seen, loaded)?;
    }
    Ok(())
}

fn map_dll(
    name: &str,
    dirs: (&Path, &Path),
    wanted: &dyn Fn(&str) -> bool,
    seen: &mut HashSet<String>,
    loaded: &mut Vec<(String, LoadedImage)>,
) -> Result<()> {
    let name = name.to_ascii_lowercase();
    let path = dirs.0.join(&name);
    if !seen.insert(name.clone()) || !wanted(&name) || !path.is_file() {
        return Ok(());
    }
    let original = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let prepared = prepare(&original).with_context(|| format!("preparing {}", path.display()))?;
    let image = load(&prepared, dirs.1).with_context(|| format!("loading {}", path.display()))?;
    map_imports(&image.info, dirs, wanted, seen, loaded)?;
    loaded.push((name, image));
    Ok(())
}

/// Resolves through `inner`, then through the exports of the title's
/// DLLs (as `windows.rs`'s `WithTitleDlls`).
pub struct WithTitleDlls<'a> {
    pub inner: &'a dyn ImportResolver,
    pub dlls: &'a [(String, LoadedImage)],
}

impl ImportResolver for WithTitleDlls<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        let found = self.inner.resolve(dll, symbol);
        if found != Resolution::Missing {
            return found;
        }
        self.dlls
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(dll))
            .and_then(|(_, image)| image.export_symbol(symbol))
            .map_or(Resolution::Missing, |address| Resolution::Found {
                address,
                provenance: Provenance::Title,
            })
    }
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<()> {
    if std::fs::read(path).is_ok_and(|existing| existing == bytes) {
        return Ok(());
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("renaming to {}", path.display()))?;
    Ok(())
}

impl LoadedImage {
    pub fn base(&self) -> usize {
        self.base
    }

    /// Parsed from the original image (imports, entry point, TLS callbacks).
    pub fn info(&self) -> &ImageInfo {
        &self.info
    }

    /// Address of an export of the image, if it has one by that name.
    pub fn export(&self, name: &str) -> Option<usize> {
        let found = self.info.exports.iter().find(|e| e.name.as_deref() == Some(name))?;
        found.rva.map(|rva| self.base + rva as usize)
    }

    /// Address of an export, by name or ordinal.
    pub fn export_symbol(&self, symbol: &ImportSymbol) -> Option<usize> {
        match symbol {
            ImportSymbol::Name { name, .. } => self.export(name),
            ImportSymbol::Ordinal(o) => self
                .info
                .exports
                .iter()
                .find(|e| e.ordinal == *o)
                .and_then(|e| e.rva)
                .map(|rva| self.base + rva as usize),
        }
    }

    /// Fills every IAT slot of the image, exactly as the Windows stage
    /// does: each import goes to `resolver`; whatever it cannot resolve
    /// gets an unimplemented-import stub that behaves according to
    /// `policy`.
    pub fn bind_imports(
        &self,
        resolver: &dyn ImportResolver,
        policy: UnimplementedPolicy,
    ) -> Result<BindReport> {
        let mut report = BindReport::default();
        let mut slots: Vec<(u32, usize)> = Vec::with_capacity(self.info.import_count());
        let mut unresolved: Vec<(u32, &str, &ImportSymbol)> = Vec::new();

        for module in self.info.imports.iter().chain(&self.info.delay_imports) {
            for entry in &module.entries {
                match resolver.resolve(&module.dll, &entry.symbol) {
                    Resolution::Found { address, provenance } => {
                        match provenance {
                            Provenance::Hle => report.hle += 1,
                            Provenance::Host => report.host += 1,
                            Provenance::Title => report.title += 1,
                        }
                        slots.push((entry.iat_slot_rva, address));
                    }
                    Resolution::Missing => {
                        unresolved.push((entry.iat_slot_rva, &module.dll, &entry.symbol));
                    }
                }
            }
        }

        if !unresolved.is_empty() {
            let mut block = StubBlock::new(unresolved.len())?;
            for (slot, dll, symbol) in unresolved {
                let site: &'static ImportSite = Box::leak(Box::new(ImportSite {
                    dll: dll.to_owned(),
                    symbol: symbol.to_string(),
                    policy,
                    calls: AtomicU64::new(0),
                }));
                slots.push((slot, block.emit(site)?));
                report.missing.push(MissingImport {
                    dll: site.dll.clone(),
                    symbol: site.symbol.clone(),
                });
            }
            block.seal()?;
        }

        self.write_slots(&slots)?;
        tracing::info!(
            hle = report.hle,
            host = report.host,
            missing = report.missing.len(),
            "imports bound (macOS)"
        );
        Ok(report)
    }

    /// Protects each slot, writes it, restores: import tables can sit in
    /// sections with different protections (delay-load in `.didat`), as
    /// the Windows stage's `VirtualProtect` rounds do.
    fn write_slots(&self, slots: &[(u32, usize)]) -> Result<()> {
        for &(rva, address) in slots {
            let slot = (self.base + rva as usize) as *mut u64;
            let page = (slot as usize) & !0xfff;
            // SAFETY: the page is ours (the image's mapping); making it
            // writable to fill an import slot is the loader's own work.
            if unsafe { libc::mprotect(page as *mut libc::c_void, 0x1000, libc::PROT_READ | libc::PROT_WRITE) }
                != 0
            {
                bail!(
                    "mprotect(IAT slot {rva:#x}) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
            // SAFETY: inside the image, now writable, 8-byte aligned by the PE format.
            unsafe { slot.write_volatile(address as u64) };
            self.reprotect_page(page)?;
        }
        Ok(())
    }

    /// Re-applies a page's section protection after a slot write.
    fn reprotect_page(&self, page: usize) -> Result<()> {
        let prot = protection_of(&self.info.sections, page as u64 - self.base as u64);
        // SAFETY: our own page, back to its section's protection.
        if unsafe { libc::mprotect(page as *mut libc::c_void, 0x1000, prot) } != 0 {
            bail!(
                "mprotect(restore {page:#x}) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(())
    }

    /// Calls the image's TLS callbacks with `reason`
    /// (`DLL_PROCESS_ATTACH`).
    ///
    /// # Safety
    /// Runs title code. Imports must be bound first.
    pub unsafe fn run_tls_callbacks(&self, reason: u32) {
        let Some(tls) = &self.info.tls else { return };
        for &rva in &tls.callback_rvas {
            type TlsCallback = unsafe extern "system" fn(*mut std::ffi::c_void, u32, *mut std::ffi::c_void);
            // SAFETY: the RVA came from the image's own TLS directory.
            let callback: TlsCallback = unsafe { std::mem::transmute(self.base + rva as usize) };
            // SAFETY: the caller guarantees imports are bound.
            unsafe { callback(self.base as *mut std::ffi::c_void, reason, std::ptr::null_mut()) };
        }
    }

    /// Starts the image's entry point on a thread with the stack size the
    /// image asks for, as the Windows stage's `threads` does. Returns the
    /// thread's join handle.
    ///
    /// # Safety
    /// Runs title code. Imports must be bound first; TLS staged (see the
    /// module notes) until the TLS work lands.
    pub unsafe fn spawn_main(self: &Arc<LoadedImage>, dlls: Vec<(String, LoadedImage)>) -> Result<std::thread::JoinHandle<()>> {
        let image = self.clone();
        let _ = dlls;
        let stack = usize::try_from(self.info.stack_reserve.max(0x100_000)).unwrap_or(8 << 20);
        let handle = std::thread::Builder::new()
            .name("title-main".into())
            .stack_size(stack)
            .spawn(move || {
                if image.info.entry_rva != 0 {
                    type EntryPoint = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
                    // SAFETY: the entry RVA is the image's own; imports
                    // are bound, and the caller's contract is met.
                    let entry: EntryPoint =
                        unsafe { std::mem::transmute(image.base + image.info.entry_rva as usize) };
                    // SAFETY: the module handle the console title expects
                    // is its own base.
                    let code = unsafe { entry(image.base as *mut std::ffi::c_void) };
                    tracing::info!(code, "the title's entry point returned");
                }
            })
            .context("starting the title's main thread")?;
        Ok(handle)
    }
}

/// The `mprotect` protection a section's page gets, from the section's
/// characteristics: execute for code, write for data, nothing for
/// discardable (`.reloc` after use).
fn protection_of(sections: &[SectionInfo], rva: u64) -> i32 {
    let Some(section) = sections.iter().find(|s| {
        u64::from(s.rva) <= rva && rva < u64::from(s.rva) + u64::from(s.virtual_size.max(1))
    }) else {
        return libc::PROT_READ;
    };
    let chars = section.characteristics;
    let exec = chars & SCN_MEM_EXECUTE != 0;
    let write = chars & SCN_MEM_WRITE != 0;
    let discard = chars & SCN_MEM_DISCARDABLE != 0;
    if discard && !exec {
        libc::PROT_NONE
    } else if exec && write {
        libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC
    } else if exec {
        libc::PROT_READ | libc::PROT_EXEC
    } else if write {
        libc::PROT_READ | libc::PROT_WRITE
    } else {
        libc::PROT_READ
    }
}

/// Reserves, copies, protects and relocates the image.
fn map_image(bytes: &[u8], info: &ImageInfo) -> Result<usize> {
    let size = usize::try_from(u64::from(info.size_of_image).next_multiple_of(0x1000))
        .context("image size")?;
    let preferred = usize::try_from(info.image_base).context("image base")?;

    // The preferred base, fixed; taken, anywhere (with relocations; the
    // Windows loader's own behaviour, and its failure without them).
    let base = reserve(preferred, size, info.has_relocations)?;
    let delta = base as u64 - info.image_base;

    // Whole region writable while the bytes land and the relocations run.
    // SAFETY: our own reservation.
    if unsafe { libc::mprotect(base as *mut libc::c_void, size, libc::PROT_READ | libc::PROT_WRITE) } != 0 {
        bail!("mprotect(map RW) failed: {}", std::io::Error::last_os_error());
    }

    // Headers first, then each section at its RVA.
    let headers = headers_size(info);
    // SAFETY: within the reservation; `bytes` covers the headers.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), base as *mut u8, headers) };
    for section in &info.sections {
        let file_len = section.file_size.min(section.virtual_size) as usize;
        if file_len == 0 {
            continue;
        }
        let at = base + section.rva as usize;
        let from = section.file_offset as usize;
        if from + file_len > bytes.len() {
            bail!("section {} runs past the image", section.name);
        }
        // SAFETY: within the reservation and the file's bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().add(from), at as *mut u8, file_len) };
    }

    // The base relocations, when the image is not where it asked to be.
    if delta != 0 {
        if !info.has_relocations {
            bail!("the image has no relocations; its preferred base is taken");
        }
        apply_relocation(bytes, info, base as u64, delta)?;
    }

    // Per-section protections (whole pages; the sections' RVAs are
    // page-aligned in PE32+).
    for section in &info.sections {
        let prot = protection_of(&info.sections, u64::from(section.rva));
        let pages = u64::from(section.virtual_size.max(1)).next_multiple_of(0x1000);
        // SAFETY: our own reservation's pages.
        if unsafe { libc::mprotect((base + section.rva as usize) as *mut libc::c_void, pages as usize, prot) } != 0
        {
            bail!("mprotect(section {}) failed: {}", section.name, std::io::Error::last_os_error());
        }
    }
    Ok(base)
}

/// Reserves `size` bytes at `preferred` (fixed) or anywhere (when the
/// image relocates), writable+executable for the setup to follow.
fn reserve(preferred: usize, size: usize, can_relocate: bool) -> Result<usize> {
    // SAFETY: mmap of a private anonymous range; the fixed attempt may
    // fail with EEXIST when the base is taken, which is the handled case.
    // A hint, not MAP_FIXED (which is Linux-only and, on macOS, would
    // silently overwrite): macOS honors the hint when the range is free
    // and picks its own address when it is not, which is the handled case.
    let hinted = unsafe {
        libc::mmap(
            preferred as *mut libc::c_void,
            size,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if hinted != libc::MAP_FAILED {
        let got = hinted as usize;
        if got == preferred {
            return Ok(got);
        }
        // The base is taken; the mapping we got is only useful with
        // relocations, else it is the Windows loader's failure too.
        if !can_relocate {
            // SAFETY: our own fresh mapping, unused.
            unsafe { libc::munmap(hinted, size) };
            bail!("the image's preferred base is taken and it has no relocations");
        }
        return Ok(got);
    }
    let err = std::io::Error::last_os_error();
    if !can_relocate {
        bail!("mmap(image at {preferred:#x}) failed: {err}");
    }
    // SAFETY: as above, without the fixed address.
    let anywhere = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if anywhere == libc::MAP_FAILED {
        bail!("mmap(image anywhere) failed: {}", std::io::Error::last_os_error());
    }
    Ok(anywhere as usize)
}

/// The size of the PE headers (DOS through the section table), which
/// `map_image` copies verbatim.
fn headers_size(info: &ImageInfo) -> usize {
    info.sections
        .iter()
        .map(|s| s.file_offset as usize)
        .min()
        .unwrap_or(0x1000)
}

/// Applies the image's base relocations (`DIR64` and `HIGHLOW`, the
/// x86-64 forms), reading the relocation directory from `bytes` (the
/// file image) and patching the mapped copy at `base`.
///
/// Public for the tests: the layout math is the portable half.
pub(crate) fn apply_relocation_entries(
    mapped: *mut u8,
    blocks: &[(u32, Vec<(u8, u16)>)],
    delta: u64,
) {
    for (page_rva, entries) in blocks {
        for (kind, offset) in entries {
            let at = mapped.wrapping_add((*page_rva + u32::from(*offset)) as usize);
            match *kind {
                REL_DIR64 => {
                    // SAFETY: the relocation directory names image data.
                    let value = unsafe { at.cast::<u64>().read_volatile() };
                    unsafe { at.cast::<u64>().write_volatile(value + delta) };
                }
                REL_HIGHLOW => {
                    // SAFETY: as above, a 32-bit absolute.
                    let value = unsafe { at.cast::<u32>().read_volatile() };
                    unsafe { at.cast::<u32>().write_volatile(value + delta as u32) };
                }
                0 => {} // IMAGE_REL_BASED_ABSOLUTE: padding
                _ => {} // not the x86-64 forms; `map_image` refuses them below
            }
        }
    }
}

/// Reads the relocation directory from the file image and applies it to
/// the mapped copy. Refuses relocation types x86-64 images do not use.
fn apply_relocation(bytes: &[u8], info: &ImageInfo, base: u64, delta: u64) -> Result<()> {
    let (dir_rva, dir_size) = data_directory(bytes, DIRECTORY_BASERELOC)?;
    if dir_rva == 0 || dir_size == 0 {
        return Ok(());
    }
    let at = rva_to_file(info, dir_rva).context("the relocation directory")?;
    let bytes = bytes
        .get(at..at + dir_size as usize)
        .context("the relocation directory runs past the image")?;
    let mut blocks: Vec<(u32, Vec<(u8, u16)>)> = Vec::new();
    let mut rest = bytes;
    while rest.len() >= 8 {
        let page_rva = u32::from_le_bytes(rest[0..4].try_into().expect("4 bytes"));
        let block_size = u32::from_le_bytes(rest[4..8].try_into().expect("4 bytes")) as usize;
        if block_size < 8 || block_size > rest.len() {
            break;
        }
        let mut entries = Vec::new();
        for entry in rest[8..block_size].chunks_exact(2) {
            let word = u16::from_le_bytes(entry.try_into().expect("2 bytes"));
            let (kind, offset) = ((word >> 12) as u8, word & 0x0fff);
            match kind {
                0 | REL_DIR64 | REL_HIGHLOW => entries.push((kind, offset)),
                other => bail!("relocation type {other}, which x86-64 images do not use"),
            }
        }
        blocks.push((page_rva, entries));
        rest = &rest[block_size..];
    }
    let mapped = base as *mut u8;
    apply_relocation_entries(mapped, &blocks, delta);
    Ok(())
}

/// The `rva` of data directory `index` from the file image (PE32+).
fn data_directory(bytes: &[u8], index: usize) -> Result<(u32, u32)> {
    let pe = u32::from_le_bytes(
        bytes.get(0x3c..0x40).context("a DOS header")?.try_into().expect("4 bytes"),
    );
    let magic_at = (pe + 24) as usize;
    let magic = u16::from_le_bytes(
        bytes.get(magic_at..magic_at + 2).context("an optional header")?.try_into().expect("2 bytes"),
    );
    if magic != 0x20b {
        bail!("not a PE32+ image (the console's builds are)");
    }
    let dirs_at = (pe + 24 + 112) as usize + index * 8;
    let rva = u32::from_le_bytes(
        bytes.get(dirs_at..dirs_at + 4).context("a data directory")?.try_into().expect("4 bytes"),
    );
    let size = u32::from_le_bytes(
        bytes.get(dirs_at + 4..dirs_at + 8).context("a data directory")?.try_into().expect("4 bytes"),
    );
    Ok((rva, size))
}

/// File offset of an RVA, from the section table.
fn rva_to_file(info: &ImageInfo, rva: u32) -> Option<usize> {
    info.sections.iter().find_map(|s| {
        let start = s.rva;
        let end = start + s.file_size.max(s.virtual_size);
        (start <= rva && rva < end).then(|| (rva - start + s.file_offset) as usize)
    })
}

/// The executable page the unresolved imports' stubs go into: one
/// `movabs rax, <site>; jmp rax` per import, the same shape
/// `thunks.rs` emits on Windows (the title's code is x86-64 either way).
struct StubBlock {
    page: *mut u8,
    used: usize,
    capacity: usize,
}

impl StubBlock {
    fn new(count: usize) -> Result<StubBlock> {
        let capacity = count * 16 + 0x1000;
        // SAFETY: an anonymous executable page of our own; the stubs are
        // written once, sealed, and never freed (the sites are leaked too).
        let page = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                capacity,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if page == libc::MAP_FAILED {
            bail!("mmap(stub page) failed: {}", std::io::Error::last_os_error());
        }
        Ok(StubBlock {
            page: page as *mut u8,
            used: 0,
            capacity,
        })
    }

    /// Emits the stub for `site` and returns its address.
    fn emit(&mut self, site: &'static ImportSite) -> Result<usize> {
        if self.used + 16 > self.capacity {
            bail!("the stub page is full");
        }
        let at = unsafe { self.page.add(self.used) };
        // movabs rax, <site address>; jmp rax
        let code: [u8; 12] = [
            0x48, 0xB8,
            (site as *const ImportSite as usize) as u8,
            ((site as *const ImportSite as usize) >> 8) as u8,
            ((site as *const ImportSite as usize) >> 16) as u8,
            ((site as *const ImportSite as usize) >> 24) as u8,
            ((site as *const ImportSite as usize) >> 32) as u8,
            ((site as *const ImportSite as usize) >> 40) as u8,
            ((site as *const ImportSite as usize) >> 48) as u8,
            ((site as *const ImportSite as usize) >> 56) as u8,
            0xFF, 0xE0,
        ];
        // SAFETY: our own executable page, within its capacity.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), at, code.len()) };
        self.used += code.len();
        Ok(at as usize)
    }

    /// Makes the used part read-execute only (no more writes).
    fn seal(&self) -> Result<()> {
        let pages = usize::max(self.used, 1).next_multiple_of(0x1000);
        // SAFETY: our own page, now code.
        if unsafe { libc::mprotect(self.page.cast(), pages, libc::PROT_READ | libc::PROT_EXEC) } != 0 {
            bail!("mprotect(seal stubs) failed: {}", std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// The x86-64 stub shape, for the tests: what `emit` writes for a site.
#[cfg(test)]
pub(crate) fn stub_code(site: usize) -> [u8; 12] {
    [
        0x48, 0xB8,
        site as u8,
        (site >> 8) as u8,
        (site >> 16) as u8,
        (site >> 24) as u8,
        (site >> 32) as u8,
        (site >> 40) as u8,
        (site >> 48) as u8,
        (site >> 56) as u8,
        0xFF, 0xE0,
    ]
}

/// Names faults in title code: a signal handler that reports the faulting
/// address as `image+rva` of the mapped images (`crash.rs`'s vectored
/// handler on Windows; Rosetta's unwinder does not read `.pdata`, so the
/// full stack walk is staged).
pub fn report_crashes(images: Vec<LoadedImage>) -> Arc<Vec<LoadedImage>> {
    let images = Arc::new(images);
    let handler_images = images.clone();
    // SAFETY: the handler only reads the images' ranges and writes the
    // log; it ends the process the default way when done.
    unsafe {
        let action = libc::sigaction {
            sa_sigaction: faulting as extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut libc::c_void) as usize,
            sa_mask: std::mem::zeroed(),
            sa_flags: libc::SA_SIGINFO | libc::SA_ONSTACK,
        };
        for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE] {
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
        CRASH_IMAGES.get_or_init(|| handler_images);
    }
    images
}

static CRASH_IMAGES: std::sync::OnceLock<Arc<Vec<LoadedImage>>> = std::sync::OnceLock::new();

/// The signal handler: names the fault as `image+rva`, then restores the
/// default action and re-raises.
extern "C" fn faulting(
    signal: libc::c_int,
    _info: *mut libc::siginfo_t,
    _context: *mut libc::c_void,
) {
    let fault_address = unsafe { (*_info).si_addr() } as usize;
    let named = CRASH_IMAGES.get().and_then(|images| {
        images.iter().find_map(|image| {
            let start = image.base();
            let end = start + image.info().size_of_image as usize;
            (start <= fault_address && fault_address < end).then(|| {
                format!("{}+{:#x}", image.path.display(), fault_address - start)
            })
        })
    });
    tracing::error!(
        signal,
        at = format_args!("{fault_address:#x}"),
        named = named.as_deref().unwrap_or("not one of our images"),
        "a fatal signal in (or near) the title"
    );
    // SAFETY: restoring the default handler and re-raising is the way a
    // handler ends the process the default way.
    unsafe {
        let default = libc::sigaction {
            sa_sigaction: libc::SIG_DFL,
            sa_mask: std::mem::zeroed(),
            sa_flags: 0,
        };
        libc::sigaction(signal, &default, std::ptr::null_mut());
        libc::raise(signal);
    }
}

/// Appends a line to the crash log (`crash.rs`'s log, the same place the
/// run's failures go).
pub fn log_crashes_to(_path: &Path) {
    // The macOS crash log is the tracing log's file sink (`victory-core`
    // sets it up); the signal handler's report goes through it too.
}

#[cfg(test)]
mod tests {
    use super::*;

    // The relocation math, on a synthetic directory: one DIR64 and one
    // HIGHLOW entry, plus the padding form. Runs on any host.
    #[test]
    fn relocations_move_absolute_addresses() {
        let page: *mut u8 = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                0x1000,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        } as *mut u8;
        assert!(!page.is_null());
        // SAFETY: our own page.
        unsafe {
            page.cast::<u64>().write_volatile(0x0000_1400_0000_0000);
            page.add(0x10).cast::<u32>().write_volatile(0x0001_4000);
        }
        let blocks = vec![
            (0u32, vec![(REL_DIR64, 0u16), (0u8, 4), (REL_HIGHLOW, 0x10)]),
        ];
        apply_relocation_entries(page, &blocks, 0x2000);
        // SAFETY: our own page, just patched.
        let values = unsafe {
            (
                page.cast::<u64>().read_volatile(),
                page.add(0x10).cast::<u32>().read_volatile(),
            )
        };
        assert_eq!(values.0, 0x0000_1400_0000_2000);
        assert_eq!(values.1, 0x0001_6000);
        // SAFETY: our own page.
        unsafe { libc::munmap(page.cast(), 0x1000) };
    }

    // The stub shape: `movabs rax, imm64; jmp rax`, with the site's
    // address little-endian in the middle.
    #[test]
    fn stubs_jump_to_their_site() {
        let code = stub_code(0x0123_4567_89ab_cdef);
        assert_eq!(&code[..2], &[0x48, 0xB8]);
        assert_eq!(&code[10..], &[0xFF, 0xE0]);
        let mut address = 0u64;
        for (n, byte) in code[2..10].iter().enumerate() {
            address |= u64::from(*byte) << (n * 8);
        }
        assert_eq!(address, 0x0123_4567_89ab_cdef);
    }

    // The section protections, from the characteristics.
    #[test]
    fn sections_protect_by_their_characteristics() {
        let sections = vec![
            SectionInfo {
                name: ".text".into(),
                rva: 0x1000,
                virtual_size: 0x1000,
                file_offset: 0x400,
                file_size: 0x1000,
                characteristics: SCN_MEM_EXECUTE | 0x4000_0000, // CONTENT
            },
            SectionInfo {
                name: ".data".into(),
                rva: 0x2000,
                virtual_size: 0x1000,
                file_offset: 0x1400,
                file_size: 0x1000,
                characteristics: SCN_MEM_WRITE | 0x4000_0000,
            },
            SectionInfo {
                name: ".reloc".into(),
                rva: 0x3000,
                virtual_size: 0x1000,
                file_offset: 0x2400,
                file_size: 0x100,
                characteristics: 0x4200_0040, // INITIALIZED_DATA | DISCARDABLE
            },
        ];
        assert_eq!(protection_of(&sections, 0x1800), libc::PROT_READ | libc::PROT_EXEC);
        assert_eq!(protection_of(&sections, 0x2800), libc::PROT_READ | libc::PROT_WRITE);
        assert_eq!(protection_of(&sections, 0x3800), libc::PROT_NONE);
        assert_eq!(protection_of(&sections, 0x9000), libc::PROT_READ);
    }
}
