//! Pipeline states from translated MSL.
//!
//! The D3D12 side's pipeline path is: console container →
//! `victory-shader`'s DXIL emitter → `ID3D12Device::CreatePipelineState`.
//! The Mac version's is: console container → the same translation
//! pipeline through `victory-shader`'s `emit::metal` → MSL source →
//! `newLibraryWithSource` → the pipeline state, with the blend, depth
//! format and write masks built from the console's state, as
//! `pipeline.rs` builds them on Windows.
//!
//! The blend and depth *words* of the console's pipeline-state stream are
//! decoded where the D3D12-typed code lives (that code owns the stream's
//! layout); this module takes the decoded shape. The in-flight pipelines
//! are cached by a content hash (the MSL's blake3, plus the formats and
//! the blend the pipeline folds in), in memory; a disk cache beside
//! `shader_cache`'s is the backlog item that outlives this module.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBlendFactor, MTLBlendOperation, MTLColorWriteMask, MTLCompareFunction,
    MTLComputePipelineState, MTLDevice, MTLLibrary, MTLFunction, MTLPixelFormat,
    MTLRenderPipelineColorAttachmentDescriptor, MTLRenderPipelineDescriptor,
    MTLRenderPipelineState,
};
use std::collections::HashMap;
use std::sync::{Mutex, mpsc};

use super::Device;
use crate::metal::resources::Samplers;

/// The blend state, as the object layer decodes it from the console's
/// pipeline stream (each factor is the Metal twin of a D3D12 blend factor
/// the tree already decodes on Windows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Blend {
    /// No blending: the target takes the shader's output as it is.
    pub enable: bool,
    pub source_color: BlendFactor,
    pub dest_color: BlendFactor,
    pub color_op: BlendOp,
    pub source_alpha: BlendFactor,
    pub dest_alpha: BlendFactor,
    pub alpha_op: BlendOp,
    pub mask: WriteMask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlendFactor {
    #[default]
    One,
    Zero,
    SourceColor,
    OneMinusSourceColor,
    SourceAlpha,
    OneMinusSourceAlpha,
    DestColor,
    OneMinusDestColor,
    DestAlpha,
    OneMinusDestAlpha,
    Source1Color,
    Source1Alpha,
    BlendConstant,
    OneMinusBlendConstant,
    SourceAlphaSaturate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlendOp {
    #[default]
    Add,
    Subtract,
    ReverseSubtract,
    Min,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WriteMask {
    pub red: bool,
    pub green: bool,
    pub blue: bool,
    pub alpha: bool,
}

/// The pipeline cache, keyed by content hash. As `pipeline/known.rs` on
/// Windows: the title re-creates the same pipelines constantly, and the
/// answer is the same one.
#[derive(Default)]
pub struct Pipelines {
    render: Mutex<HashMap<u64, Retained<ProtocolObject<dyn MTLRenderPipelineState>>>>,
    compute: Mutex<HashMap<u64, Retained<ProtocolObject<dyn MTLComputePipelineState>>>>,
    libraries: Mutex<HashMap<u64, Retained<ProtocolObject<dyn MTLLibrary>>>>,
    /// The static samplers (the console's sampler words, decoded once).
    pub samplers: Samplers,
}

impl Pipelines {
    /// Compiles MSL source into a library (`newLibraryWithSource`), with
    /// the compile errors reported the way the D3D12 side reports
    /// `D3DCompile` failures: named, with the source, and fatal at the
    /// first one.
    pub fn library(
        &self,
        device: &Device,
        msl: &str,
        name: &str,
    ) -> Retained<ProtocolObject<dyn MTLLibrary>> {
        let key = hash_u64(msl.as_bytes());
        if let Some(lib) = self.libraries.lock().expect("the library cache").get(&key) {
            return lib.clone();
        }
        let source = objc2_foundation::NSString::from_str(msl);
        let (send, take) = mpsc::channel();
        let semaphore = dispatch2::DispatchSemaphore::new(0);
        let waiter = semaphore.clone();
        let sender = Mutex::new(send);
        // SAFETY: the block runs once, on Metal's compile thread, and
        // hands back the library or an error; the semaphore makes this
        // thread wait for it.
        let block = block2::RcBlock::new(
            move |lib: *mut ProtocolObject<dyn MTLLibrary>, err: *mut objc2_foundation::NSError| {
                let result = if err.is_null() {
                    // SAFETY: the compile handed us a retained library.
                    (unsafe { Retained::from_raw(lib) }).ok_or_else(|| "nil library".into())
                } else {
                    // SAFETY: the error is retained by the callback.
                    let text = unsafe { Retained::from_raw(err) }
                        .map(|e| e.localizedDescription().to_string())
                        .unwrap_or_else(|| "compile error".into());
                    Err(text)
                };
                let _ = sender.lock().expect("the library sender").send(result);
                waiter.signal();
            },
        );
        // SAFETY: the block lives as long as the call (the API copies it).
        unsafe {
            device.raw().newLibraryWithSource_options_completionHandler(
                &source,
                None,
                block2::RcBlock::as_ptr(&block),
            );
        }
        let _ = semaphore.try_acquire(dispatch2::DispatchTime::FOREVER);
        let lib = take.recv().expect("the compile answer").unwrap_or_else(|text| {
            crate::metal_fail!(
                "MSL compile of {name} failed: {text}\n(the MSL is in the log below)\n{msl}"
            )
        });
        self.libraries
            .lock()
            .expect("the library cache")
            .insert(key, lib.clone());
        lib
    }

    /// The vertex or fragment function of a compiled library.
    pub fn function(
        lib: &ProtocolObject<dyn MTLLibrary>,
        name: &str,
    ) -> Retained<ProtocolObject<dyn MTLFunction>> {
        lib.newFunctionWithName(&objc2_foundation::NSString::from_str(name)).unwrap_or_else(
            || crate::metal_fail!("the MSL library has no function named {name}"),
        )
    }

    /// A render pipeline state, from the functions, the target formats
    /// and the decoded blend.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        device: &Device,
        library: &ProtocolObject<dyn MTLLibrary>,
        vertex: &str,
        fragment: &str,
        targets: &[MTLPixelFormat],
        blend: &Blend,
        depth_format: Option<MTLPixelFormat>,
    ) -> Retained<ProtocolObject<dyn MTLRenderPipelineState>> {
        let mut key_bytes = Vec::with_capacity(96 + targets.len() * 8);
        key_bytes.extend_from_slice(blake3::hash(vertex.as_bytes()).as_bytes());
        key_bytes.extend_from_slice(blake3::hash(fragment.as_bytes()).as_bytes());
        key_bytes.extend(targets.iter().flat_map(|f| f.0.to_le_bytes()));
        key_bytes.extend_from_slice(&blend_digest(blend));
        key_bytes.push(depth_format.map_or(0xff, |f| (f.0 & 0xff) as u8));
        let key = blake3::hash(&key_bytes).as_bytes().iter().fold(0u64, |v, b| (v << 8) | u64::from(*b));
        if let Some(p) = self.render.lock().expect("the render cache").get(&key) {
            return p.clone();
        }
        let desc =  MTLRenderPipelineDescriptor::new() ;
        desc.setVertexFunction(Some(&Self::function(library, vertex)));
        desc.setFragmentFunction(Some(&Self::function(library, fragment)));
        desc.setLabel(Some(&objc2_foundation::NSString::from_str(&format!("{vertex}/{fragment}"))));
        for (i, format) in targets.iter().enumerate() {
            // SAFETY: the index is within the descriptor's 8 attachments.
            let attachment = unsafe { desc.colorAttachments().objectAtIndexedSubscript(i) };
            attachment.setPixelFormat(*format);
            apply_blend(&attachment, blend);
        }
        if let Some(depth_format) = depth_format {
            desc.setDepthAttachmentPixelFormat(depth_format);
        }
        // SAFETY: the descriptor is ours; the error form is the one that
        // reports like the D3D12 side's CreatePipelineState.
        let state =  device.raw().newRenderPipelineStateWithDescriptor_error(&desc) 
            .unwrap_or_else(|error| {
                crate::metal_fail!(
                    "render pipeline {vertex}/{fragment} failed: {}",
                    error.localizedDescription()
                )
            });
        self.render
            .lock()
            .expect("the render cache")
            .insert(key, state.clone());
        state
    }

    /// A compute pipeline state, from the function alone (Metal's compute
    /// pipelines bind nothing at creation).
    pub fn compute(
        &self,
        device: &Device,
        library: &ProtocolObject<dyn MTLLibrary>,
        function: &str,
    ) -> Retained<ProtocolObject<dyn MTLComputePipelineState>> {
        let key = hash_u64(function.as_bytes());
        if let Some(p) = self.compute.lock().expect("the compute cache").get(&key) {
            return p.clone();
        }
        let function = Self::function(library, function);
        // SAFETY: the function is a made one; the error form reports as
        // above.
        let state =  device.raw().newComputePipelineStateWithFunction_error(&function) 
            .unwrap_or_else(|error| {
                crate::metal_fail!(
                    "compute pipeline {} failed: {}",
                    function.name(),
                    error.localizedDescription()
                )
            });
        self.compute
            .lock()
            .expect("the compute cache")
            .insert(key, state.clone());
        state
    }
}

/// The blend's digest: the factors and ops and mask, one byte each.
pub(crate) fn blend_digest(blend: &Blend) -> [u8; 12] {
    let factor = |f: BlendFactor| match f {
        BlendFactor::One => 0u8,
        BlendFactor::Zero => 1,
        BlendFactor::SourceColor => 2,
        BlendFactor::OneMinusSourceColor => 3,
        BlendFactor::SourceAlpha => 4,
        BlendFactor::OneMinusSourceAlpha => 5,
        BlendFactor::DestColor => 6,
        BlendFactor::OneMinusDestColor => 7,
        BlendFactor::DestAlpha => 8,
        BlendFactor::OneMinusDestAlpha => 9,
        BlendFactor::Source1Color => 10,
        BlendFactor::Source1Alpha => 11,
        BlendFactor::BlendConstant => 12,
        BlendFactor::OneMinusBlendConstant => 13,
        BlendFactor::SourceAlphaSaturate => 14,
    };
    let op = |o: BlendOp| match o {
        BlendOp::Add => 0u8,
        BlendOp::Subtract => 1,
        BlendOp::ReverseSubtract => 2,
        BlendOp::Min => 3,
        BlendOp::Max => 4,
    };
    let mut out = [0u8; 12];
    out[0] = u8::from(blend.enable);
    out[1] = factor(blend.source_color);
    out[2] = factor(blend.dest_color);
    out[3] = op(blend.color_op);
    out[4] = factor(blend.source_alpha);
    out[5] = factor(blend.dest_alpha);
    out[6] = op(blend.alpha_op);
    out[7] = u8::from(blend.mask.red)
        | u8::from(blend.mask.green) << 1
        | u8::from(blend.mask.blue) << 2
        | u8::from(blend.mask.alpha) << 3;
    out
}

/// The blend state onto a color attachment, exactly the D3D12
/// `RenderTargetBlendDesc` fields.
fn apply_blend(attachment: &MTLRenderPipelineColorAttachmentDescriptor, blend: &Blend) {
    attachment.setBlendingEnabled(blend.enable);
    if !blend.enable {
        return;
    }
    attachment.setSourceRGBBlendFactor(factor(blend.source_color));
    attachment.setDestinationRGBBlendFactor(factor(blend.dest_color));
    attachment.setRgbBlendOperation(op(blend.color_op));
    attachment.setSourceAlphaBlendFactor(factor(blend.source_alpha));
    attachment.setDestinationAlphaBlendFactor(factor(blend.dest_alpha));
    attachment.setAlphaBlendOperation(op(blend.alpha_op));
    attachment.setWriteMask(write_mask(blend.mask));
}

fn factor(f: BlendFactor) -> MTLBlendFactor {
    match f {
        BlendFactor::One => MTLBlendFactor::One,
        BlendFactor::Zero => MTLBlendFactor::Zero,
        BlendFactor::SourceColor => MTLBlendFactor::SourceColor,
        BlendFactor::OneMinusSourceColor => MTLBlendFactor::OneMinusSourceColor,
        BlendFactor::SourceAlpha => MTLBlendFactor::SourceAlpha,
        BlendFactor::OneMinusSourceAlpha => MTLBlendFactor::OneMinusSourceAlpha,
        BlendFactor::DestColor => MTLBlendFactor::DestinationColor,
        BlendFactor::OneMinusDestColor => MTLBlendFactor::OneMinusDestinationColor,
        BlendFactor::DestAlpha => MTLBlendFactor::DestinationAlpha,
        BlendFactor::OneMinusDestAlpha => MTLBlendFactor::OneMinusDestinationAlpha,
        BlendFactor::Source1Color => MTLBlendFactor::Source1Color,
        BlendFactor::Source1Alpha => MTLBlendFactor::Source1Alpha,
        BlendFactor::BlendConstant => MTLBlendFactor::BlendColor,
        BlendFactor::OneMinusBlendConstant => MTLBlendFactor::OneMinusBlendColor,
        BlendFactor::SourceAlphaSaturate => MTLBlendFactor::SourceAlphaSaturated,
    }
}

fn op(o: BlendOp) -> MTLBlendOperation {
    match o {
        BlendOp::Add => MTLBlendOperation::Add,
        BlendOp::Subtract => MTLBlendOperation::Subtract,
        BlendOp::ReverseSubtract => MTLBlendOperation::ReverseSubtract,
        BlendOp::Min => MTLBlendOperation::Min,
        BlendOp::Max => MTLBlendOperation::Max,
    }
}

fn write_mask(mask: WriteMask) -> MTLColorWriteMask {
    let mut out = MTLColorWriteMask::None;
    if mask.red {
        out |= MTLColorWriteMask::Red;
    }
    if mask.green {
        out |= MTLColorWriteMask::Green;
    }
    if mask.blue {
        out |= MTLColorWriteMask::Blue;
    }
    if mask.alpha {
        out |= MTLColorWriteMask::Alpha;
    }
    out
}

/// A stable 64-bit digest of bytes, for the in-memory caches' keys.
fn hash_u64(bytes: &[u8]) -> u64 {
    blake3::hash(bytes).as_bytes().iter().fold(0u64, |v, b| (v << 8) | u64::from(*b))
}

/// The comparison functions, for the depth-stencil state (staged with the
/// depth-state object the object layer's depth word lands in).
#[allow(dead_code)]
pub(crate) fn compare(word: u8) -> MTLCompareFunction {
    match word & 7 {
        1 => MTLCompareFunction::Never,
        2 => MTLCompareFunction::Less,
        3 => MTLCompareFunction::Equal,
        4 => MTLCompareFunction::LessEqual,
        5 => MTLCompareFunction::Greater,
        6 => MTLCompareFunction::NotEqual,
        7 => MTLCompareFunction::GreaterEqual,
        _ => MTLCompareFunction::Always,
    }
}
