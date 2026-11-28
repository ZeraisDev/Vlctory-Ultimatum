//! Buffers and textures on the Metal device.
//!
//! The console's memory is unified and so is Apple silicon's: a resource
//! in `MTLStorageMode::Shared` is one memory the title's code and the GPU
//! both see. Where the D3D12 side keeps a copy engine between the two
//! (`upload.rs`, `card.rs`, the residency work), the Mac version hands
//! the title's mapping straight to the GPU — `newBufferWithBytesNoCopy`
//! wraps a page-aligned region of the title's memory as a Metal buffer
//! without copying it, which is what `map_alias` does for the D3D12 side
//! and what the console's own resource placement does.
//!
//! Discrete-GPU Macs (Intel-era) would take `StorageMode::Managed`, where
//! Metal keeps its own copy and the driver syncs it; the unified check
//! ([`Device::unified`]) picks, as DXGI's UMA/CCD queries do on Windows.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBuffer, MTLDevice, MTLPixelFormat, MTLResource, MTLResourceOptions, MTLTexture,
    MTLTextureDescriptor, MTLTextureType, MTLTextureUsage,
};

use super::Device;
use std::collections::HashMap;
use std::sync::Mutex;

/// The pixel formats the console's textures come as, on Metal. The keys
/// are the console format ids (`victory-formats`' texture layouts); the
/// values the `MTLPixelFormat`s that hold the same bits. Formats Metal
/// has no bits-compatible encoding for are staged in `docs/macos-port.md`'s
/// ledger, as the D3D12 side stages its own unmapped formats.
pub(crate) fn pixel_format(id: u32) -> Option<MTLPixelFormat> {
    use MTLPixelFormat as F;
    Some(match id {
        // Color, 32-bit and smaller.
        0x01 => F::RGBA8Unorm,
        0x02 => F::RGBA8Unorm_sRGB,
        0x03 => F::BGRA8Unorm,
        0x04 => F::BGRA8Unorm_sRGB,
        0x05 => F::RGB10A2Unorm,
        0x06 => F::RG11B10Float,
        0x07 => F::RGB9E5Float,
        // 16-bit.
        0x11 => F::R16Float,
        0x12 => F::R16Uint,
        0x13 => F::R16Sint,
        // Wide floats.
        0x20 => F::RGBA16Float,
        0x21 => F::RGBA32Float,
        0x22 => F::R32Float,
        0x23 => F::R32Uint,
        0x24 => F::R32Sint,
        0x25 => F::RG32Float,
        // Depth.
        0x30 => F::Depth32Float,
        0x31 => F::Depth32Float_Stencil8,
        // Block compression, bits-compatible everywhere.
        0x40 => F::BC1_RGBA,
        0x41 => F::BC2_RGBA,
        0x42 => F::BC3_RGBA,
        0x43 => F::BC4_RUnorm,
        0x44 => F::BC5_RGUnorm,
        0x45 => F::BC6H_RGBFloat,
        0x46 => F::BC7_RGBAUnorm,
        0x47 => F::BC7_RGBAUnorm_sRGB,
        _ => return None,
    })
}

/// The resource options a resource takes, by the device's memory model.
pub(crate) fn storage_options(unified: bool) -> MTLResourceOptions {
    if unified {
        MTLResourceOptions::StorageModeShared
    } else {
        MTLResourceOptions::StorageModeManaged
    }
}

/// A buffer: the console's plain memory. `StorageMode::Shared` on Apple
/// silicon — the title's CPU writes are the GPU's reads, no copy.
#[derive(Clone)]
pub struct Buffer {
    buf: Retained<ProtocolObject<dyn objc2_metal::MTLBuffer>>,
    size: u64,
}

impl Buffer {
    /// Allocates `size` bytes of GPU-visible memory.
    pub fn new(device: &Device, size: u64) -> Option<Buffer> {
        if size > device.max_buffer_length() || size == 0 {
            return None;
        }
        // SAFETY: length within `maxBufferLength`, checked above.
        let buf = 
        device
            .raw()
            .newBufferWithLength_options(
                usize::try_from(size).unwrap_or(usize::MAX),
                storage_options(device.unified()),
            )
?;
        Some(Buffer { buf, size })
    }

    /// Allocates with initial bytes.
    pub fn with_bytes(device: &Device, bytes: &[u8]) -> Option<Buffer> {
        let buf = Buffer::new(device, bytes.len() as u64)?;
        // SAFETY: `contents` on a Shared/Managed buffer is the CPU's own
        // pointer; the range is ours and non-empty (`new` checks size).
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr(),
                buf.raw().contents().as_ptr().cast::<u8>(),
                bytes.len(),
            )
        };
        Some(buf)
    }

    /// Wraps an existing, page-aligned region as a buffer without a copy
    /// (`newBufferWithBytesNoCopy`): the title's own memory, mapped, as
    /// the console's resources are. `bytes` must start page-aligned and
    /// `size` must be a multiple of the page size (macOS's page is
    /// 16 KiB; `victory-hle`'s macOS memory module reserves that way).
    ///
    /// # Safety
    /// The caller must keep `[bytes, bytes + size)` mapped, writable and
    /// page-aligned for the buffer's whole life.
    pub unsafe fn alias(device: &Device, bytes: *mut u8, size: u64) -> Option<Buffer> {
        let pointer = std::ptr::NonNull::new(bytes.cast::<std::ffi::c_void>())
            .unwrap_or_else(|| crate::metal_fail!("an alias over a null pointer"));
        // SAFETY: the caller's contract above is the method's own; the
        // buffer holds no reference to a deallocator.
        let buf = unsafe {
            device
                .raw()
                .newBufferWithBytesNoCopy_length_options_deallocator(
                    pointer,
                    usize::try_from(size).unwrap_or(usize::MAX),
                    storage_options(device.unified()),
                    None,
                )
        }?;
        Some(Buffer { buf, size })
    }

    /// The CPU's pointer into the buffer's memory.
    pub fn contents(&self) -> *mut u8 {
        // SAFETY: contents() is the buffer's own pointer.
         self.buf.contents() .as_ptr().cast()
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// The GPU address, for bindless argument tables (`bindless.rs`).
    pub fn gpu_address(&self) -> u64 {
        self.buf.gpuAddress()
    }

    pub fn label(&self, text: &str) {
        self.buf.setLabel(Some(&NSString::from_str(text)));
    }

    /// The raw buffer, for the encoders.
    pub(crate) fn raw(&self) -> &Retained<ProtocolObject<dyn objc2_metal::MTLBuffer>> {
        &self.buf
    }
}

/// A texture: the console's tiling is undone by `victory-formats`
/// (`texture.rs`'s detiling) and the result lands here linearly, as the
/// D3D12 side's `texture.rs` does for its own uploads.
#[derive(Clone)]
pub struct Texture {
    tex: Retained<ProtocolObject<dyn MTLTexture>>,
    format: MTLPixelFormat,
    width: u32,
    height: u32,
    depth: u32,
}

impl Texture {
    /// Makes a texture of `format`, `width` x `height` x `depth`, with
    /// `mips` mip levels and `layers` array layers (a cube map is six
    /// layers of `MTLTextureType::Cube`).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device: &Device,
        format: MTLPixelFormat,
        width: u32,
        height: u32,
        depth: u32,
        mips: u32,
        cube: bool,
        render_target: bool,
    ) -> Option<Texture> {
        if width == 0 || height == 0 {
            return None;
        }
        let desc = MTLTextureDescriptor::new();
        // SAFETY: the setters take plain values; the descriptor is ours
        // and the sizes are within the limits the caller checked.
        unsafe {
            desc.setPixelFormat(format);
            desc.setWidth(usize::try_from(width).unwrap_or(1));
            desc.setHeight(usize::try_from(height).unwrap_or(1));
            if depth > 1 {
                desc.setTextureType(MTLTextureType::Type3D);
                desc.setDepth(usize::try_from(depth).unwrap_or(1));
            } else if cube {
                desc.setTextureType(MTLTextureType::TypeCube);
            }
            desc.setMipmapLevelCount(usize::try_from(mips.max(1)).unwrap_or(1));
        }
        desc.setStorageMode(if device.unified() {
            objc2_metal::MTLStorageMode::Shared
        } else {
            objc2_metal::MTLStorageMode::Managed
        });
        desc.setUsage(if render_target {
            MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite
        } else {
            MTLTextureUsage::ShaderRead | MTLTextureUsage::ShaderWrite
        });
        // SAFETY: the descriptor is ours; newTextureWithDescriptor never
        // faults (it returns nil for an unsupported format).
        let tex =  device.raw().newTextureWithDescriptor(&desc) ?;
        Some(Texture {
            tex,
            format,
            width,
            height,
            depth: depth.max(1),
        })
    }

    pub fn format(&self) -> MTLPixelFormat {
        self.format
    }

    pub fn size(&self) -> (u32, u32, u32) {
        (self.width, self.height, self.depth)
    }

    pub fn label(&self, text: &str) {
        self.tex.setLabel(Some(&NSString::from_str(text)));
    }

    /// Writes `bytes` into a mip level (`replaceRegion`), rows at
    /// `bytes_per_row`, depth slices at `bytes_per_image` — the same call
    /// the D3D12 side's upload path ends in.
    #[allow(clippy::too_many_arguments)]
    pub fn replace(
        &self,
        bytes: &[u8],
        bytes_per_row: u32,
        bytes_per_image: u32,
        origin: (u32, u32),
        size: (u32, u32),
        mip: u32,
    ) {
        let region = objc2_metal::MTLRegion {
            origin: objc2_metal::MTLOrigin {
                x: usize::try_from(origin.0).unwrap_or(0),
                y: usize::try_from(origin.1).unwrap_or(0),
                z: 0,
            },
            size: objc2_metal::MTLSize {
                width: usize::try_from(size.0.max(1)).unwrap_or(1),
                height: usize::try_from(size.1.max(1)).unwrap_or(1),
                depth: 1,
            },
        };
        // SAFETY: `bytes` covers the region at the given strides (the
        // caller's contract, as with D3D12's UpdateSubresource).
        unsafe {
            self.tex
                .replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(
                    region,
                    usize::try_from(mip).unwrap_or(0),
                    0,
                    std::ptr::NonNull::new(bytes.as_ptr().cast_mut().cast())
                        .unwrap_or_else(|| crate::metal_fail!("an upload with no bytes")),
                    usize::try_from(bytes_per_row).unwrap_or(0),
                    usize::try_from(bytes_per_image).unwrap_or(0),
                );
        }
    }

    /// The raw texture, for the encoders and the clear path.
    pub(crate) fn raw(&self) -> &Retained<ProtocolObject<dyn MTLTexture>> {
        &self.tex
    }
}

/// The static samplers ([`crate::descriptor`]'s console sampler words on
/// the D3D12 side): Metal takes descriptor objects, not words, so the
/// sampler words are decoded once and cached (`sampler.rs`'s role on
/// Windows).
#[derive(Default)]
pub struct Samplers {
    made: Mutex<HashMap<u64, Retained<ProtocolObject<dyn objc2_metal::MTLSamplerState>>>>,
}

impl Samplers {
    /// The sampler state for a console sampler word (the 16-byte
    /// descriptor's bits, decoded per `victory-formats`' sampler layout).
    pub fn state(
        &self,
        device: &Device,
        word: u64,
    ) -> Retained<ProtocolObject<dyn objc2_metal::MTLSamplerState>> {
        let mut made = self.made.lock().expect("the sampler cache");
        if let Some(s) = made.get(&word) {
            return s.clone();
        }
        let desc =  objc2_metal::MTLSamplerDescriptor::new() ;
        // The word's low bits carry the filters; the console's encoding
        // matches the D3D12 sampler bits the tree already decodes
        // (`descriptor.rs`), and the Metal filters line up with them.
        desc.setMinFilter(filter(word, 4));
        desc.setMagFilter(filter(word, 8));
        desc.setMipFilter(mip_filter(word));
        desc.setCompareFunction(compare(word));
        desc.setLodMinClamp(lod(word, 28));
        desc.setLodMaxClamp(lod(word, 36));
        // SAFETY: the descriptor is ours.
        let state =  device.raw().newSamplerStateWithDescriptor(&desc) .unwrap_or_else(
            || {
                crate::metal_fail!(
                    "a console sampler word would not become a Metal sampler"
                )
            },
        );
        made.insert(word, state.clone());
        state
    }
}

/// `MTLSamplerMinMagFilter` from the console word's bits at `shift`.
fn filter(word: u64, shift: u32) -> objc2_metal::MTLSamplerMinMagFilter {
    match (word >> shift) & 3 {
        1 => objc2_metal::MTLSamplerMinMagFilter::Linear,
        _ => objc2_metal::MTLSamplerMinMagFilter::Nearest,
    }
}

/// `MTLSamplerMipFilter` from the console word's mip bits.
fn mip_filter(word: u64) -> objc2_metal::MTLSamplerMipFilter {
    match (word >> 12) & 3 {
        1 => objc2_metal::MTLSamplerMipFilter::Nearest,
        2 => objc2_metal::MTLSamplerMipFilter::Linear,
        _ => objc2_metal::MTLSamplerMipFilter::NotMipmapped,
    }
}

/// Comparison samplers: the comparison function bits (bit 0x80 of the
/// filter word says "comparison", as `emit/mod.rs` documents the console's
/// encoding on the D3D12 side).
fn compare(word: u64) -> objc2_metal::MTLCompareFunction {
    let function = (word >> 20) & 7;
    if (word >> 16) & 0x80 == 0 {
        return objc2_metal::MTLCompareFunction::Always;
    }
    use objc2_metal::MTLCompareFunction as F;
    match function {
        1 => F::Never,
        2 => F::Less,
        3 => F::Equal,
        4 => F::LessEqual,
        5 => F::Greater,
        6 => F::NotEqual,
        7 => F::GreaterEqual,
        _ => F::Always,
    }
}

/// The console's LOD clamps are 4.4 fixed-point words; Metal takes f32.
fn lod(word: u64, shift: u32) -> f32 {
    let bits = ((word >> shift) & 0xff) as f32;
    bits / 16.0
}
