//! The command stream: the D3D12.X surface, encoded into Metal command
//! buffers.
//!
//! On Windows, the title's command lists arrive as method calls and the
//! host replays them on D3D12 (`list.rs` records, `host.rs` translates).
//! The Mac version's list path ends in the same shape here: a
//! [`Stream`] of [`Command`]s, one per console call, encoded onto Metal's
//! encoders — a render pass per target set, a blit encoder for the
//! copies, a compute encoder for the dispatches, and the present at the
//! frame's end.
//!
//! The commands are the core of the console's surface (draws, dispatches,
//! clears, copies, uploads, barriers, present). The wider surface —
//! indirect draws, query heaps, tiles — is the staged work listed in
//! `docs/macos-port.md`'s ledger, as the D3D12 side's own modules stage
//! theirs; each is one arm of [`Command`]'s match when its console call
//! is wired.
//!
//! Barriers: Metal orders memory between its encoders and passes itself;
//! what needs marking inside one encoder is a barrier naming the
//! resources it covers, which needs the resource tracking that lands
//! with the object-layer wiring — [`Command::Barrier`] is a pass-
//! boundary point until then, as the docs of each arm say.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCompareFunction,
    MTLComputeCommandEncoder, MTLBlitCommandEncoder, MTLDepthStencilDescriptor, MTLLoadAction,
    MTLLibrary,
    MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLStoreAction,
    MTLCullMode, MTLDevice, MTLIndexType, MTLViewport, MTLScissorRect, MTLWinding,
};
use std::collections::HashMap;
use std::sync::Mutex;

use super::resources::{Buffer, Texture};
use super::pipelines::Blend;
use super::Window;

/// What the picture renders into: a texture (the swap chain's drawable,
/// or a render target of the title's).
#[derive(Clone)]
pub enum Target {
    Texture(Texture),
    /// The drawable's texture (present's own).
    Drawable(Texture),
}

impl Target {
    fn texture(&self) -> &Texture {
        match self {
            Target::Texture(t) | Target::Drawable(t) => t,
        }
    }
}

/// One console command, the core surface.
#[derive(Clone)]
pub enum Command {
    /// `SetRenderTargets`: begin a pass over these targets. `clears` per
    /// target: the clear color, or the pass loads.
    SetRenderTargets {
        targets: Vec<Target>,
        depth: Option<Texture>,
        clears: Vec<Option<[f32; 4]>>,
        clear_depth: Option<f32>,
    },
    /// End of the pass.
    EndRenderPass,
    /// `SetPipelineState`: the compiled MSL's function pair.
    SetRenderPipeline {
        library: Retained<ProtocolObject<dyn MTLLibrary>>,
        vertex: String,
        fragment: String,
        blend: Blend,
        depth_format: Option<MTLPixelFormatAlias>,
        targets: Vec<MTLPixelFormatAlias>,
    },
    /// `SetComputePipeline`.
    SetComputePipeline {
        library: Retained<ProtocolObject<dyn MTLLibrary>>,
        function: String,
    },
    /// `IASetPrimitiveTopology`, for the draws until the next one.
    SetTopology(PrimitiveTopology),
    /// `OMSetDepthStencilState`: the console's depth compare and writes.
    SetDepthStencil {
        compare: Option<DepthCompare>,
        write_depth: bool,
    },
    /// `RSSetViewports` (the title's single viewport is the shape all the
    /// recorded runs show).
    SetViewport { x: f64, y: f64, w: f64, h: f64 },
    /// `RSSetScissorRects`.
    SetScissor { x: u32, y: u32, w: u32, h: u32 },
    /// Culling: the console's winding and cull mode words.
    SetCulling { cull_back: bool, clockwise: bool },
    /// Binding: buffers per stage, at the MSL binding indices
    /// (`emit::metal`'s contract: buffers `[[buffer(n)]]`, textures
    /// `[[texture(n)]]`, samplers `[[sampler(n)]]`).
    BindBuffer { vertex: bool, index: u64, buffer: Buffer, offset: u64 },
    BindTexture { fragment: bool, index: u64, texture: Texture },
    BindSampler { fragment: bool, index: u64, word: u64 },
    /// `Draw` / `DrawInstanced`.
    Draw { vertex_count: u32, instance_count: u32, vertex_start: u32 },
    /// `DrawIndexed` / `DrawIndexedInstanced`.
    DrawIndexed {
        index_count: u32,
        instance_count: u32,
        index_start: u32,
        indices: Buffer,
        index_type: IndexWidth,
    },
    /// `Dispatch`: the console's group counts are the MSL threadgroups
    /// (`emit::metal` keeps the console's thread-group size in
    /// `[threads(...)]`).
    Dispatch { groups: (u32, u32, u32), threads: (u32, u32, u32) },
    /// `CopyBufferRegion` (blit).
    CopyBuffer { from: Buffer, to: Buffer, from_offset: u64, to_offset: u64, size: u64 },
    /// `CopyTextureRegion` (blit; whole texture, the shape the uploads
    /// take).
    CopyTexture { from: Texture, to: Texture },
    /// A texture upload: bytes straight into the texture
    /// (`replaceRegion`), the detiled bytes `victory-formats` made.
    UploadTexture {
        texture: Texture,
        bytes: Vec<u8>,
        bytes_per_row: u32,
        bytes_per_image: u32,
        origin: (u32, u32),
        size: (u32, u32),
        mip: u32,
    },
    /// `ClearRenderTargetView` / `ClearDepthStencilView`, as the pass's
    /// load action when the target starts a pass; the standalone form is
    /// a pass of its own.
    ClearTarget { target: Target, color: Option<[f32; 4]>, depth: Option<f32> },
    /// A memory barrier inside the current encoder (see the module docs).
    Barrier,
    /// Present: the frame is over (`swap.Present` on Windows).
    Present,
}

/// The console's pixel formats, as the object layer names them (`metal`
/// keeps Metal's own enum one layer down, in `resources::pixel_format`).
pub type MTLPixelFormatAlias = u32;

/// The console's topology, as the D3D12 side's `D3D12_PRIMITIVE_TOPOLOGY
/// ` comes in; the triangles-only shape the title draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrimitiveTopology {
    #[default]
    Triangle,
    TriangleStrip,
    Line,
    Point,
}

impl PrimitiveTopology {
    fn metal(self) -> MTLPrimitiveType {
        match self {
            PrimitiveTopology::Triangle => MTLPrimitiveType::Triangle,
            PrimitiveTopology::TriangleStrip => MTLPrimitiveType::TriangleStrip,
            PrimitiveTopology::Line => MTLPrimitiveType::Line,
            PrimitiveTopology::Point => MTLPrimitiveType::Point,
        }
    }
}

/// The console's depth comparison, as `pipeline.rs` decodes it on the
/// D3D12 side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepthCompare {
    Never,
    Less,
    Equal,
    LessEqual,
    Greater,
    NotEqual,
    GreaterEqual,
    Always,
}

impl DepthCompare {
    fn metal(self) -> MTLCompareFunction {
        match self {
            DepthCompare::Never => MTLCompareFunction::Never,
            DepthCompare::Less => MTLCompareFunction::Less,
            DepthCompare::Equal => MTLCompareFunction::Equal,
            DepthCompare::LessEqual => MTLCompareFunction::LessEqual,
            DepthCompare::Greater => MTLCompareFunction::Greater,
            DepthCompare::NotEqual => MTLCompareFunction::NotEqual,
            DepthCompare::GreaterEqual => MTLCompareFunction::GreaterEqual,
            DepthCompare::Always => MTLCompareFunction::Always,
        }
    }
}

/// The console's index widths (16 and 32 bits; the same two D3D12 takes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexWidth {
    U16,
    U32,
}

impl IndexWidth {
    fn metal(self) -> MTLIndexType {
        match self {
            IndexWidth::U16 => MTLIndexType::UInt16,
            IndexWidth::U32 => MTLIndexType::UInt32,
        }
    }

    fn bytes(self) -> u64 {
        match self {
            IndexWidth::U16 => 2,
            IndexWidth::U32 => 4,
        }
    }
}

/// A submitted frame's worth of commands, as the lists hand them over.
#[derive(Default)]
pub struct Stream {
    pub commands: Vec<Command>,
}

impl Stream {
    pub fn new() -> Stream {
        Stream::default()
    }

    pub fn push(&mut self, command: Command) {
        self.commands.push(command);
    }
}

/// The depth-stencil states, cached by their words (Metal makes one
/// `MTLDepthStencilState` per combination; the D3D12 side keeps the
/// same cache in `pipeline.rs`).
struct DepthStates {
    made: Mutex<HashMap<u64, Retained<ProtocolObject<dyn objc2_metal::MTLDepthStencilState>>>>,
}

impl Default for DepthStates {
    fn default() -> Self {
        DepthStates {
            made: Mutex::new(HashMap::new()),
        }
    }
}

impl DepthStates {
    fn state(
        &self,
        device: &super::Device,
        compare: Option<DepthCompare>,
        write_depth: bool,
    ) -> Retained<ProtocolObject<dyn objc2_metal::MTLDepthStencilState>> {
        let key = u64::from(compare.map(|c| c as u8).unwrap_or(0xff)) << 8 | u64::from(write_depth);
        if let Some(s) = self.made.lock().expect("the depth-state cache").get(&key) {
            return s.clone();
        }
        let desc =  MTLDepthStencilDescriptor::new() ;
        if let Some(compare) = compare {
            desc.setDepthCompareFunction(compare.metal());
            desc.setDepthWriteEnabled(write_depth);
        }
        // SAFETY: the descriptor is ours.
        let state =  device.raw().newDepthStencilStateWithDescriptor(&desc) 
            .unwrap_or_else(|| crate::metal_fail!("Metal would not give a depth-stencil state"));
        self.made
            .lock()
            .expect("the depth-state cache")
            .insert(key, state.clone());
        state
    }
}

/// The exec state: the caches the stream's encoders draw from.
pub struct Exec {
    pipelines: super::pipelines::Pipelines,
    depth: DepthStates,
}

impl Default for Exec {
    fn default() -> Self {
        Exec::new()
    }
}

impl Exec {
    pub fn new() -> Exec {
        Exec {
            pipelines: super::pipelines::Pipelines::default(),
            depth: DepthStates::default(),
        }
    }

    /// Runs one stream on one command buffer: the encoders come and go as
    /// the commands ask, and the present closes the frame.
    pub fn execute(&self, host: &super::Host, window: &Window, stream: &Stream) {
        let buffer = host.queue.command_buffer();
        buffer.setLabel(Some(&objc2_foundation::NSString::from_str("victory frame")));
        let mut pass: Option<Retained<ProtocolObject<dyn objc2_metal::MTLRenderCommandEncoder>>> =
            None;
        let mut topology = PrimitiveTopology::default();
        let mut drawable: Option<super::window::Drawable> = None;

        for command in &stream.commands {
            match command {
                Command::SetRenderTargets { targets, depth, clears, clear_depth } => {
                    if let Some(pass) = pass.take() {
                        end_pass(&pass);
                    }
                    let wants_drawable = targets.iter().any(|t| matches!(t, Target::Drawable(_)));
                    if wants_drawable {
                        drawable = Some(window.acquire());
                    }
                    let desc = MTLRenderPassDescriptor::renderPassDescriptor();
                    for (i, (target, clear)) in targets.iter().zip(clears).enumerate() {
                        let texture = match target {
                            Target::Drawable(_) => {
                                drawable.as_ref().expect("the drawable, just taken").texture.clone()
                            }
                            Target::Texture(t) => t.raw().clone(),
                        };
                        // SAFETY: the index is within the pass's 8
                        // attachments (the console's bound, checked below
                        // by Metal for any beyond its own limit).
                        let attachment = unsafe {
                            desc.colorAttachments().objectAtIndexedSubscript(i)
                        };
                        attachment.setTexture(Some(&texture));
                        match clear {
                            Some(color) => {
                                attachment.setLoadAction(MTLLoadAction::Clear);
                                attachment.setClearColor(MTLClearColor {
                                    red: f64::from(color[0]),
                                    green: f64::from(color[1]),
                                    blue: f64::from(color[2]),
                                    alpha: f64::from(color[3]),
                                });
                            }
                            None => attachment.setLoadAction(MTLLoadAction::Load),
                        }
                        attachment.setStoreAction(MTLStoreAction::Store);
                    }
                    if let Some(texture) = depth.as_ref() {
                        let attachment = desc.depthAttachment();
                        attachment.setTexture(Some(texture.raw()));
                        if let Some(&value) = clear_depth.as_ref() {
                            attachment.setLoadAction(MTLLoadAction::Clear);
                            attachment.setClearDepth(f64::from(value));
                        } else {
                            attachment.setLoadAction(MTLLoadAction::Load);
                        }
                        attachment.setStoreAction(MTLStoreAction::Store);
                    }
                    // SAFETY: the descriptor is configured above.
                    pass = Some( buffer.renderCommandEncoderWithDescriptor(&desc) 
                        .unwrap_or_else(|| crate::metal_fail!("Metal would not give a render encoder")));
                }
                Command::EndRenderPass => {
                    if let Some(pass) = pass.take() {
                        end_pass(&pass);
                    }
                }
                Command::SetRenderPipeline { library, vertex, fragment, blend, depth_format, targets } => {
                    let Some(pass) = pass.as_ref() else {
                        crate::metal_fail!("a pipeline set with no render pass open");
                    };
                    let formats: Vec<_> = targets
                        .iter()
                        .filter_map(|f| super::resources::pixel_format(*f))
                        .collect();
                    let state = self.pipelines.render(
                        &host.device,
                        library,
                        vertex,
                        fragment,
                        &formats,
                        blend,
                        depth_format.and_then(super::resources::pixel_format),
                    );
                    // SAFETY: the encoder is open; setting its state is
                    // its own call.
                     pass.setRenderPipelineState(&state) ;
                }
                Command::SetComputePipeline { library, function } => {
                    let state = self.pipelines.compute(&host.device, library, function);
                    let encoder =  buffer.computeCommandEncoder() 
                        .unwrap_or_else(|| crate::metal_fail!("Metal would not give a compute encoder"));
                    // SAFETY: a fresh encoder; the state is a made one.
                     encoder.setComputePipelineState(&state) ;
                    end_compute(&encoder);
                }
                Command::SetTopology(primitive) => {
                    topology = *primitive;
                }
                Command::SetDepthStencil { compare, write_depth } => {
                    if let Some(pass) = pass.as_ref() {
                        let state = self.depth.state(&host.device, *compare, *write_depth);
                        // SAFETY: the encoder is open.
                         pass.setDepthStencilState(Some(&state)) ;
                    }
                }
                Command::SetViewport { x, y, w, h } => {
                    if let Some(pass) = pass.as_ref() {
                        // SAFETY: the encoder is open.
                        
                        pass.setViewport(MTLViewport {
                            originX: *x,
                            originY: *y,
                            width: *w,
                            height: *h,
                            znear: 0.0,
                            zfar: 1.0,
                        })
;
                    }
                }
                Command::SetScissor { x, y, w, h } => {
                    if let Some(pass) = pass.as_ref() {
                        // SAFETY: the encoder is open.
                        
                        pass.setScissorRect(MTLScissorRect {
                            x: usize::try_from(*x).unwrap_or(0),
                            y: usize::try_from(*y).unwrap_or(0),
                            width: usize::try_from((*w).max(1)).unwrap_or(1),
                            height: usize::try_from((*h).max(1)).unwrap_or(1),
                        })
;
                    }
                }
                Command::SetCulling { cull_back, clockwise } => {
                    if let Some(pass) = pass.as_ref() {
                        // SAFETY: the encoder is open.
                        
                        pass.setCullMode(if *cull_back { MTLCullMode::Back } else { MTLCullMode::None });
                        pass.setFrontFacingWinding(if *clockwise {
                            MTLWinding::Clockwise
                        } else {
                            MTLWinding::CounterClockwise
                        });

                    }
                }
                Command::BindBuffer { vertex, index, buffer: bound, offset } => {
                    if let Some(pass) = pass.as_ref() {
                        // SAFETY: the encoder is open; the buffer is ours.
                        unsafe {
                            if *vertex {
                                pass.setVertexBuffer_offset_atIndex(Some(bound.raw()), nsl(*offset), nsl(*index));
                            } else {
                                pass.setFragmentBuffer_offset_atIndex(Some(bound.raw()), nsl(*offset), nsl(*index));
                            }
                        }
                    }
                }
                Command::BindTexture { fragment, index, texture } => {
                    if let Some(pass) = pass.as_ref() {
                        // SAFETY: the encoder is open; the texture is ours.
                        unsafe {
                            if *fragment {
                                pass.setFragmentTexture_atIndex(Some(texture.raw()), nsl(*index));
                            } else {
                                pass.setVertexTexture_atIndex(Some(texture.raw()), nsl(*index));
                            }
                        }
                    }
                }
                Command::BindSampler { fragment, index, word } => {
                    if let Some(pass) = pass.as_ref() {
                        let sampler = self.pipelines.samplers.state(&host.device, *word);
                        // SAFETY: the encoder is open; the sampler state
                        // is a made one.
                        unsafe {
                            if *fragment {
                                pass.setFragmentSamplerState_atIndex(Some(&sampler), nsl(*index));
                            } else {
                                pass.setVertexSamplerState_atIndex(Some(&sampler), nsl(*index));
                            }
                        }
                    }
                }
                Command::Draw { vertex_count, instance_count, vertex_start } => {
                    if let Some(pass) = pass.as_ref() {
                        // SAFETY: the encoder is open.
                        unsafe {
                            pass.drawPrimitives_vertexStart_vertexCount_instanceCount(
                                topology.metal(),
                                nsl(u64::from(*vertex_start)),
                                nsl(u64::from(*vertex_count)),
                                nsl(u64::from(*instance_count)),
                            );
                        }
                    }
                }
                Command::DrawIndexed { index_count, instance_count, index_start, indices, index_type } => {
                    if let Some(pass) = pass.as_ref() {
                        // SAFETY: the encoder is open; the index buffer is
                        // ours and the range is within it.
                        unsafe {
                            pass.drawIndexedPrimitives_indexCount_indexType_indexBuffer_indexBufferOffset_instanceCount(
                                topology.metal(),
                                nsl(u64::from(*index_count)),
                                index_type.metal(),
                                indices.raw(),
                                nsl(u64::from(*index_start) * index_type.bytes()),
                                nsl(u64::from(*instance_count)),
                            );
                        }
                    }
                }
                Command::Dispatch { groups, threads } => {
                    let encoder =  buffer.computeCommandEncoder() 
                        .unwrap_or_else(|| crate::metal_fail!("Metal would not give a compute encoder"));
                    let size = objc2_metal::MTLSize {
                        width: nsl(u64::from(threads.0)),
                        height: nsl(u64::from(threads.1)),
                        depth: nsl(u64::from(threads.2)),
                    };
                    let groups = objc2_metal::MTLSize {
                        width: nsl(u64::from(groups.0)),
                        height: nsl(u64::from(groups.1)),
                        depth: nsl(u64::from(groups.2)),
                    };
                    // SAFETY: the encoder is fresh; the sizes are the MSL's
                    // own thread group shape.
                     encoder.dispatchThreadgroups_threadsPerThreadgroup(groups, size) ;
                    end_compute(&encoder);
                }
                Command::CopyBuffer { from, to, from_offset, to_offset, size } => {
                    let encoder =  buffer.blitCommandEncoder() 
                        .unwrap_or_else(|| crate::metal_fail!("Metal would not give a blit encoder"));
                    // SAFETY: the ranges are the console call's own,
                    // bounds-checked when it was recorded.
                    unsafe {
                        encoder.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                            from.raw(),
                            nsl(*from_offset),
                            to.raw(),
                            nsl(*to_offset),
                            nsl(*size),
                        );
                    }
                    end_blit(&encoder);
                }
                Command::CopyTexture { from, to } => {
                    let encoder =  buffer.blitCommandEncoder() 
                        .unwrap_or_else(|| crate::metal_fail!("Metal would not give a blit encoder"));
                    let (w, h, d) = from.size();
                    // SAFETY: whole-texture copies of the same format and
                    // size, the shape the console's own copies take.
                    unsafe {
                        encoder.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                            from.raw(),
                            0,
                            0,
                            objc2_metal::MTLOrigin { x: 0, y: 0, z: 0 },
                            objc2_metal::MTLSize {
                                width: nsl(u64::from(w)),
                                height: nsl(u64::from(h)),
                                depth: nsl(u64::from(d)),
                            },
                            to.raw(),
                            0,
                            0,
                            objc2_metal::MTLOrigin { x: 0, y: 0, z: 0 },
                        );
                    }
                    end_blit(&encoder);
                }
                Command::UploadTexture { texture, bytes, bytes_per_row, bytes_per_image, origin, size, mip } => {
                    texture.replace(
                        bytes,
                        *bytes_per_row,
                        *bytes_per_image,
                        *origin,
                        *size,
                        *mip,
                    );
                }
                Command::ClearTarget { target, color, depth } => {
                    // A pass of its own: one attachment, load Clear, store
                    // Store — the D3D12 side's fast-clear shape.
                    let desc = MTLRenderPassDescriptor::renderPassDescriptor();
                    let texture = match target {
                        Target::Drawable(_) => {
                            let d = window.acquire();
                            let tex = d.texture.clone();
                            drawable = Some(d);
                            tex
                        }
                        Target::Texture(t) => t.raw().clone(),
                    };
                    // SAFETY: attachment 0 is within the pass's own array.
                    let attachment = unsafe {
                        desc.colorAttachments().objectAtIndexedSubscript(0)
                    };
                    attachment.setTexture(Some(&texture));
                    if let Some(color) = color {
                        attachment.setLoadAction(MTLLoadAction::Clear);
                        attachment.setClearColor(MTLClearColor {
                            red: f64::from(color[0]),
                            green: f64::from(color[1]),
                            blue: f64::from(color[2]),
                            alpha: f64::from(color[3]),
                        });
                    } else {
                        attachment.setLoadAction(MTLLoadAction::Load);
                    }
                    attachment.setStoreAction(MTLStoreAction::Store);
                    if let Some(depth) = depth {
                        let depth_attachment = desc.depthAttachment();
                        depth_attachment.setTexture(Some(&texture));
                        depth_attachment.setLoadAction(MTLLoadAction::Clear);
                        depth_attachment.setClearDepth(f64::from(*depth));
                        depth_attachment.setStoreAction(MTLStoreAction::Store);
                    }
                    // SAFETY: the descriptor is configured above.
                    let pass =  buffer.renderCommandEncoderWithDescriptor(&desc) 
                        .unwrap_or_else(|| crate::metal_fail!("Metal would not give a render encoder"));
                    end_pass(&pass);
                }
                Command::Barrier => {
                    // Pass-boundary point until the resource tracking
                    // lands (see the module docs and this arm's command).
                }
                Command::Present => {
                    if let Some(pass) = pass.take() {
                        end_pass(&pass);
                    }
                    if let Some(drawable) = drawable.take() {
                        drawable.present();
                    }
                }
            }
        }
        // An unterminated stream ends like a present-less frame: the
        // encoders close, nothing shows (as `Present(0)`'s early return).
        if let Some(pass) = pass {
            end_pass(&pass);
        }
        // SAFETY: the buffer is fully encoded and not committed.
         buffer.commit() ;
    }
}


/// `NSUInteger`, which is `usize` on every Apple target; the console's
/// counts come in as `u32`/`u64` and go out as this.
fn nsl(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// Ends a render pass (Metal's `endEncoding`, once).
fn end_pass(pass: &ProtocolObject<dyn objc2_metal::MTLRenderCommandEncoder>) {
    // SAFETY: an open encoder; ending it once is its own call.
     pass.endEncoding() ;
}

fn end_compute(encoder: &ProtocolObject<dyn objc2_metal::MTLComputeCommandEncoder>) {
    // SAFETY: an open encoder; ending it once is its own call.
     encoder.endEncoding() ;
}

fn end_blit(encoder: &ProtocolObject<dyn objc2_metal::MTLBlitCommandEncoder>) {
    // SAFETY: an open encoder; ending it once is its own call.
     encoder.endEncoding() ;
}
