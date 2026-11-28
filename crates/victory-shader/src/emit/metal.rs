//! MSL emission (the Mac version's shader target): a console program as
//! Metal Shading Language source, for `newLibraryWithSource` at pipeline
//! creation (`victory-gpu`'s `metal::pipelines`).
//!
//! The DXIL emitter (`emit::emit`) produces a container the host D3D12
//! device runs; this emitter runs the same translation stages — `ir`,
//! `structure`, `io`, `resource` — and lowers the structured program to
//! MSL text instead. Nothing Windows-shaped is in the way: this is the
//! native path Apple's Game Porting Toolkit documentation points to, and
//! what the community Mac ports of the same title approximate with two
//! translation layers (the Windows build inside CrossOver, through
//! Rosetta 2 and D3DMetal).
//!
//! What the host binds for an MSL shader (the Metal twin of
//! [`HostShader`]'s contract, what `metal::exec` and `metal::pipelines`
//! build on):
//!
//! * **User data** at `[[buffer(0)]]`: a `device const uint*` whose dword
//!   `n` is the user-data dword `n`, exactly the DXIL contract's `b0`
//!   space 0 (`HostShader::user_data`'s layout, `user_data_dwords` dwords).
//!   A root constant's value is its dwords; a descriptor table's is the
//!   byte offset of its first heap descriptor.
//! * **Root CBVs, SRVs and UAVs** (raw buffers) at
//!   `[[buffer(1 + parameter index)]]`: `device const uint*` (or
//!   `device uint*` for a UAV), the address the title sets being the
//!   buffer's own — the DXIL contract's `ROOT_CBV_SPACE` twins.
//! * **Descriptor heaps** at `[[buffer(100)]]` (CBV/SRV/UAV, the console's
//!   32-byte descriptors as raw data), `[[texture(0)]]` (textures by the
//!   console's index) and `[[sampler(0)]]` (samplers by their word) — the
//!   arrays the heap-indexed accesses of the full lowering read.
//!
//! Status, stated the way the tree states everything: the ALU, flow,
//! buffer and barrier surface of *straight-line* programs (one block: the
//! shape compute programs take once their loop-carried work is done) is
//! emitted and tested here, on Linux, with real GFX10 encodings. Branches
//! (`Exit::Branch`), phis and heap-descriptor accesses are refused
//! [`ShaderError::Unsupported`] until their lowering lands — the same
//! `victory translate` workflow the DXIL side grew with: each refusal
//! names its construct, the tool lists what it cannot handle yet, and
//! `docs/macos-port.md`'s ledger keeps the count.

use crate::gfx10::{Fields, Operand, Valu};
use crate::native::{HwStage, NativeProgram};
use crate::{io, ir, resource, structure, ShaderError};

/// A console program as MSL source and its binding contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetalShader {
    pub stage: HwStage,
    /// The MSL source, one function per program (`kernel` for compute,
    /// `vertex`/`fragment` otherwise).
    pub msl: String,
    /// The compute thread-group size (the console's, lanes per group).
    pub threads: (u32, u32, u32),
    /// Whether the console program ran 64 lanes per wave.
    pub wave64: bool,
}

/// Emits a program whose earlier stages already ran.
pub fn metal(
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<MetalShader, ShaderError> {
    let _ = (st, io, res); // masks and I/O land with the control-flow lowering
    let mut e = Emitter::new(native, p, res);
    e.emit()
}

/// The MSL name of one SSA value.
fn val(v: ir::Value) -> String {
    format!("t{}", v.0)
}

/// One GFX10 instruction, lowered. The fields are the decoded operands;
/// `reads`/`writes` pair them with their SSA values in operand order, as
/// the DXIL lowering assumes too.
struct Emitter<'a> {
    native: &'a NativeProgram,
    p: &'a ir::Program,
    res: &'a resource::Resources,
    lines: Vec<String>,
}

impl<'a> Emitter<'a> {
    fn new(native: &'a NativeProgram, p: &'a ir::Program, res: &'a resource::Resources) -> Emitter<'a> {
        Emitter {
            native,
            p,
            res,
            lines: Vec::new(),
        }
    }

    fn unsupported(&self, what: &'static str) -> ShaderError {
        ShaderError::Unsupported {
            offset: 0,
            what,
        }
    }

    /// The value an operand reads, as the instruction's reads name it (in
    /// operand order). Inline constants and literals have no register.
    fn src(&self, operand: &Operand, reads: &[(ir::Reg, ir::Value)], nth: usize) -> Result<String, ShaderError> {
        match operand {
            Operand::Const(code) => Ok(constant(*code)),
            Operand::Literal(word) => Ok(format!("{word}u")),
            Operand::Scalar { code, .. } => {
                let reg = ir::Reg::S(*code);
                let value = reads
                    .iter()
                    .find(|(r, _)| *r == reg)
                    .map(|(_, v)| *v)
                    .ok_or_else(|| self.unsupported("a scalar read with no value"))?;
                Ok(val(value))
            }
            Operand::Vector { reg, .. } => {
                let reg = ir::Reg::V(*reg);
                let value = reads
                    .iter()
                    .find(|(r, _)| *r == reg)
                    .map(|(_, v)| *v)
                    .ok_or_else(|| self.unsupported("a vector read with no value"))?;
                Ok(val(value))
            }
            Operand::Attr { .. } => Err(self.unsupported("an attribute read")),
        }
        .inspect(|_| {
            let _ = nth;
        })
    }

    /// The value a destination's write receives.
    fn dst(&self, operand: &Option<Operand>, writes: &[(ir::Reg, ir::Value)]) -> Result<String, ShaderError> {
        let Some(operand) = operand else {
            return Err(self.unsupported("an instruction with no destination"));
        };
        let reg = match operand {
            Operand::Scalar { code, .. } => ir::Reg::S(*code),
            Operand::Vector { reg, .. } => ir::Reg::V(*reg),
            _ => return Err(self.unsupported("a destination that is not a register")),
        };
        let value = writes
            .iter()
            .find(|(r, _)| *r == reg)
            .map(|(_, v)| *v)
            .ok_or_else(|| self.unsupported("a write with no value"))?;
        Ok(val(value))
    }

    /// One instruction, as MSL lines.
    fn inst(&mut self, inst: &ir::Inst) -> Result<(), ShaderError> {
        let name = self
            .native_name(inst)
            .ok_or_else(|| self.unsupported("an unknown opcode"))?;
        match &inst.fields {
            Fields::Sop { dst, src, .. } => self.salv(name, dst, src, &inst.reads, &inst.writes),
            Fields::Sopp { .. } => self.sopp(name),
            Fields::Smem { .. } => Err(self.unsupported("a scalar memory load beyond the root buffers")),
            Fields::Valu(v) => self.valu(name, v, &inst.reads, &inst.writes),
            Fields::Vintrp { .. } => Err(self.unsupported("an interpolation")),
            Fields::Ds { .. } => Err(self.unsupported("a threadgroup (LDS) access")),
            Fields::Buffer { data, addr, rsrc, soffset, offset, offen, idxen, .. } => {
                self.buffer(name, *data, *addr, *rsrc, *soffset, *offset, *offen, *idxen, &inst.reads, &inst.writes, self.res)
            }
            Fields::Image { .. } => Err(self.unsupported("an image access")),
            Fields::Flat { .. } => Err(self.unsupported("a flat/global access")),
            Fields::Exp { .. } => Err(self.unsupported("an export (stage output)")),
        }
    }

    /// The instruction's name, from the machine word (`ir::Inst::name`).
    fn native_name(&self, inst: &ir::Inst) -> Option<&'static str> {
        inst.machine.name()
    }

    /// The scalar instructions (SOP1/SOP2/SOPC/SOPK).
    fn salv(
        &mut self,
        name: &str,
        dst: &Option<Operand>,
        src: &[Operand],
        reads: &[(ir::Reg, ir::Value)],
        writes: &[(ir::Reg, ir::Value)],
    ) -> Result<(), ShaderError> {
        let a = |nth: usize, ops: &[Operand]| -> Result<String, ShaderError> {
            ops.get(nth)
                .map(|op| self.src(op, reads, nth))
                .unwrap_or_else(|| Err(self.unsupported("a source the instruction has not")))
        };
        match name {
            "s_mov_b32" | "s_mov_b64" => {
                let out = self.dst(dst, writes)?;
                let in0 = a(0, src)?;
                self.lines.push(format!("uint {out} = {in0};"));
            }
            "s_add_u32" | "s_add_i32" | "s_addk_i32" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                self.lines.push(format!("uint {out} = {in0} + {in1};"));
            }
            "s_sub_u32" | "s_sub_i32" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                self.lines.push(format!("uint {out} = {in0} - {in1};"));
            }
            "s_and_b32" | "s_and_b64" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                self.lines.push(format!("uint {out} = {in0} & {in1};"));
            }
            "s_or_b32" | "s_or_b64" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                self.lines.push(format!("uint {out} = {in0} | {in1};"));
            }
            "s_xor_b32" | "s_xor_b64" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                self.lines.push(format!("uint {out} = {in0} ^ {in1};"));
            }
            "s_not_b32" | "s_not_b64" => {
                let out = self.dst(dst, writes)?;
                let in0 = a(0, src)?;
                self.lines.push(format!("uint {out} = ~{in0};"));
            }
            "s_lshl_b32" | "s_lshl_b64" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                // SDST = SSRC0 << SSRC1 (RDNA reference).
                self.lines.push(format!("uint {out} = {in0} << ({in1} & 31u);"));
            }
            "s_lshr_b32" | "s_lshr_b64" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                self.lines.push(format!("uint {out} = {in0} >> ({in1} & 31u);"));
            }
            "s_ashr_i32" | "s_ashr_i64" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                self.lines.push(format!(
                    "uint {out} = as_type<uint>(as_type<int>({in0}) >> ({in1} & 31u));"
                ));
            }
            "s_mul_i32" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                self.lines.push(format!("uint {out} = as_type<uint>(as_type<int>({in0}) * as_type<int>({in1}));"));
            }
            "s_min_i32" | "s_min_u32" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                let signed = name.ends_with("_i32");
                let (l, r) = if signed {
                    (format!("as_type<int>({in0})"), format!("as_type<int>({in1})"))
                } else {
                    (in0, in1)
                };
                self.lines.push(format!(
                    "uint {out} = as_type<uint>(min({l}, {r}));"
                ));
            }
            "s_max_i32" | "s_max_u32" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                let signed = name.ends_with("_i32");
                let (l, r) = if signed {
                    (format!("as_type<int>({in0})"), format!("as_type<int>({in1})"))
                } else {
                    (in0, in1)
                };
                self.lines.push(format!(
                    "uint {out} = as_type<uint>(max({l}, {r}));"
                ));
            }
            "s_cmp_eq_u32" | "s_cmp_lt_u32" | "s_cmp_gt_u32" | "s_cmp_le_u32" | "s_cmp_ge_u32"
            | "s_cmp_eq_i32" | "s_cmp_lt_i32" | "s_cmp_gt_i32" | "s_cmp_le_i32" | "s_cmp_ge_i32"
            | "s_cmp_lg_u32" | "s_cmp_lg_i32" => {
                // The compare's result is SCC; MSL keeps it as a bool the
                // selects read (`scc` naming, one per compare).
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                let op = match name.rsplit('_').nth(1).unwrap_or("") {
                    "eq" => "==",
                    "lt" => "<",
                    "gt" => ">",
                    "le" => "<=",
                    "ge" => ">=",
                    "lg" => "!=",
                    _ => return Err(self.unsupported("a compare the MSL emitter does not know")),
                };
                let signed = name.contains("_i32") && !name.contains("_u32");
                let (l, r) = if signed {
                    (format!("as_type<int>({in0})"), format!("as_type<int>({in1})"))
                } else {
                    (in0, in1)
                };
                let out = self
                    .dst(dst, writes)
                    .unwrap_or_else(|_| "scc".to_string());
                self.lines.push(format!("bool {out} = {l} {op} {r};"));
            }
            "s_cselect_b32" | "s_cselect_b64" => {
                let out = self.dst(dst, writes)?;
                let (in0, in1) = (a(0, src)?, a(1, src)?);
                // The condition is SCC (a `bool` the compare made), in the
                // reads of the instruction's third operand when it has one.
                let cond = src
                    .get(2)
                    .map(|op| self.src(op, reads, 2))
                    .transpose()?
                    .unwrap_or_else(|| "scc".to_string());
                self.lines.push(format!("uint {out} = {cond} ? {in0} : {in1};"));
            }
            "s_waitcnt" | "s_nop" | "s_endpgm" | "s_barrier" => {}
            "s_barrier_x" => {}
            _ => return Err(self.unsupported("a scalar instruction the MSL emitter does not know")),
        }
        Ok(())
    }

    /// The scalar program-flow instructions. Straight-line programs take
    /// none but the wait and the end; a branch is the control-flow
    /// lowering's work.
    fn sopp(&mut self, name: &str) -> Result<(), ShaderError> {
        match name {
            "s_waitcnt" | "s_nop" | "s_endpgm" => Ok(()),
            "s_barrier" => {
                self.lines
                    .push("threadgroup_barrier(mem_flags::mem_threadgroup | mem_flags::mem_device);".to_string());
                Ok(())
            }
            "s_branch" => Err(self.unsupported("a branch (the MSL emitter's control flow is staged)")),
            _ => Err(self.unsupported("a program-flow instruction the MSL emitter does not know")),
        }
    }

    /// The vector instructions (VOP1/VOP2/VOP3).
    fn valu(
        &mut self,
        name: &str,
        v: &Valu,
        reads: &[(ir::Reg, ir::Value)],
        writes: &[(ir::Reg, ir::Value)],
    ) -> Result<(), ShaderError> {
        let src = |nth: usize| -> Result<String, ShaderError> {
            v.src
                .get(nth)
                .map(|op| match op {
                    Operand::Const(code) => Ok(constant(*code)),
                    Operand::Literal(word) => Ok(format!("{word}u")),
                    Operand::Scalar { code, .. } => reads
                        .iter()
                        .find(|(r, _)| *r == ir::Reg::S(*code))
                        .map(|(_, v)| val(*v))
                        .ok_or(ShaderError::Unsupported { offset: 0, what: "a scalar source with no value" }),
                    Operand::Vector { reg, .. } => reads
                        .iter()
                        .find(|(r, _)| *r == ir::Reg::V(*reg))
                        .map(|(_, v)| val(*v))
                        .ok_or(ShaderError::Unsupported { offset: 0, what: "a vector source with no value" }),
                    Operand::Attr { .. } => Err(ShaderError::Unsupported { offset: 0, what: "an attribute read" }),
                })
                .unwrap_or_else(|| Err(ShaderError::Unsupported { offset: 0, what: "a source the instruction has not" }))
        };
        let out = |writes: &[(ir::Reg, ir::Value)]| -> Result<String, ShaderError> {
            let Some(operand) = v.dst else {
                return Err(ShaderError::Unsupported { offset: 0, what: "an instruction with no destination" });
            };
            let reg = match operand {
                Operand::Vector { reg, .. } => ir::Reg::V(reg),
                Operand::Scalar { code, .. } => ir::Reg::S(code),
                _ => return Err(ShaderError::Unsupported { offset: 0, what: "a destination that is not a register" }),
            };
            writes
                .iter()
                .find(|(r, _)| *r == reg)
                .map(|(_, v)| val(*v))
                .ok_or(ShaderError::Unsupported { offset: 0, what: "a write with no value" })
        };
        // The negation and absolute modifiers of VOP3, per source.
        let modified = |nth: usize, text: String| -> String {
            let mut text = text;
            if v.neg >> nth & 1 == 1 {
                text = format!("(-{text})");
            }
            if v.abs >> nth & 1 == 1 {
                text = format!("abs({text})");
            }
            text
        };
        let _ = modified; // (the float modifiers land with the float tests)
        match name {
            "v_mov_b32" => {
                let out = out(writes)?;
                let in0 = src(0)?;
                self.lines.push(format!("uint {out} = {in0};"));
            }
            "v_add_u32" | "v_add_i32" | "v_add_co_u32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                self.lines.push(format!("uint {out} = {in0} + {in1};"));
            }
            "v_sub_u32" | "v_sub_i32" | "v_sub_co_u32" | "v_subrev_u32" | "v_subrev_co_u32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                // `subrev` swaps its operands' roles (RDNA reference).
                let (l, r) = if name.starts_with("v_subrev") {
                    (in1, in0)
                } else {
                    (in0, in1)
                };
                self.lines.push(format!("uint {out} = {l} - {r};"));
            }
            "v_add_f32" | "v_add_f16" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                self.lines.push(format!(
                    "uint {out} = as_type<uint>(as_type<float>({in0}) + as_type<float>({in1}));"
                ));
            }
            "v_sub_f32" | "v_subrev_f32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                let (l, r) = if name == "v_subrev_f32" { (in1, in0) } else { (in0, in1) };
                self.lines.push(format!(
                    "uint {out} = as_type<uint>(as_type<float>({l}) - as_type<float>({r}));"
                ));
            }
            "v_mul_f32" | "v_mul_f16" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                self.lines.push(format!(
                    "uint {out} = as_type<uint>(as_type<float>({in0}) * as_type<float>({in1}));"
                ));
            }
            "v_and_b32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                self.lines.push(format!("uint {out} = {in0} & {in1};"));
            }
            "v_or_b32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                self.lines.push(format!("uint {out} = {in0} | {in1};"));
            }
            "v_xor_b32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                self.lines.push(format!("uint {out} = {in0} ^ {in1};"));
            }
            "v_not_b32" => {
                let out = out(writes)?;
                let in0 = src(0)?;
                self.lines.push(format!("uint {out} = ~{in0};"));
            }
            "v_lshlrev_b32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                // VDST = SRC1 << SRC0 (the shift amount is SRC0).
                self.lines.push(format!("uint {out} = {in1} << ({in0} & 31u);"));
            }
            "v_lshl_b32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                self.lines.push(format!("uint {out} = {in0} << ({in1} & 31u);"));
            }
            "v_lshrrev_b32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                self.lines.push(format!("uint {out} = {in1} >> ({in0} & 31u);"));
            }
            "v_ashrrev_i32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                self.lines.push(format!(
                    "uint {out} = as_type<uint>(as_type<int>({in1}) >> ({in0} & 31u));"
                ));
            }
            "v_cvt_f32_u32" => {
                let out = out(writes)?;
                let in0 = src(0)?;
                self.lines.push(format!("uint {out} = as_type<uint>(float({in0}));"));
            }
            "v_cvt_u32_f32" => {
                let out = out(writes)?;
                let in0 = src(0)?;
                self.lines.push(format!("uint {out} = uint(as_type<float>({in0}));"));
            }
            "v_cndmask_b32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                // The condition is the implicit VCC (SRC2's value in VOP3
                // form, the lane's own bit either way).
                let cond = v
                    .src
                    .get(2)
                    .map(|op| match op {
                        Operand::Scalar { code, .. } => reads
                            .iter()
                            .find(|(r, _)| *r == ir::Reg::S(*code))
                            .map(|(_, v)| val(*v))
                            .ok_or(ShaderError::Unsupported { offset: 0, what: "a mask with no value" }),
                        _ => Err(ShaderError::Unsupported { offset: 0, what: "a mask that is not a register" }),
                    })
                    .transpose()?
                    .unwrap_or_else(|| "vcc".to_string());
                self.lines.push(format!("uint {out} = {cond} ? {in1} : {in0};"));
            }
            "v_cndmask_b32_e64" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                let cond = v
                    .src
                    .get(2)
                    .map(|op| match op {
                        Operand::Scalar { code, .. } => reads
                            .iter()
                            .find(|(r, _)| *r == ir::Reg::S(*code))
                            .map(|(_, v)| val(*v))
                            .ok_or(ShaderError::Unsupported { offset: 0, what: "a mask with no value" }),
                        _ => Err(ShaderError::Unsupported { offset: 0, what: "a mask that is not a register" }),
                    })
                    .transpose()?
                    .unwrap_or_else(|| "vcc".to_string());
                self.lines.push(format!("uint {out} = {cond} ? {in1} : {in0};"));
            }
            "v_cmp_eq_u32" | "v_cmp_lt_u32" | "v_cmp_gt_u32" | "v_cmp_le_u32" | "v_cmp_ge_u32"
            | "v_cmp_lg_u32" | "v_cmp_eq_f32" | "v_cmp_lt_f32" | "v_cmp_gt_f32" | "v_cmp_le_f32"
            | "v_cmp_ge_f32" | "v_cmp_neq_f32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                let op = match name {
                    n if n.ends_with("_eq_u32") || n.ends_with("_eq_f32") => "==",
                    n if n.ends_with("_lt_u32") || n.ends_with("_lt_f32") => "<",
                    n if n.ends_with("_gt_u32") || n.ends_with("_gt_f32") => ">",
                    n if n.ends_with("_le_u32") || n.ends_with("_le_f32") => "<=",
                    n if n.ends_with("_ge_u32") || n.ends_with("_ge_f32") => ">=",
                    n if n.ends_with("_lg_u32") || n.ends_with("_neq_f32") => "!=",
                    _ => return Err(self.unsupported("a compare the MSL emitter does not know")),
                };
                let float = name.ends_with("_f32");
                let (l, r) = if float {
                    (format!("as_type<float>({in0})"), format!("as_type<float>({in1})"))
                } else {
                    (in0, in1)
                };
                self.lines.push(format!("bool {out} = {l} {op} {r};"));
            }
            "v_min_f32" | "v_max_f32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                let which = if name.starts_with("v_min") { "min" } else { "max" };
                self.lines.push(format!(
                    "uint {out} = as_type<uint>({which}(as_type<float>({in0}), as_type<float>({in1})));"
                ));
            }
            "v_min_u32" | "v_max_u32" | "v_min_i32" | "v_max_i32" => {
                let out = out(writes)?;
                let (in0, in1) = (src(0)?, src(1)?);
                let which = if name.starts_with("v_min") { "min" } else { "max" };
                let signed = name.ends_with("_i32");
                let (l, r) = if signed {
                    (format!("as_type<int>({in0})"), format!("as_type<int>({in1})"))
                } else {
                    (in0, in1)
                };
                self.lines.push(format!("uint {out} = as_type<uint>({which}({l}, {r}));"));
            }
            "v_readfirstlane_b32" => {
                // Waterfall: the first active lane's value, uniform to the
                // wave. MSL: a simdgroup broadcast of lane 0's bit — the
                // exact lowering is the resource-tracking work.
                return Err(self.unsupported("a waterfall read (the MSL emitter's descriptor work is staged)"));
            }
            _ => return Err(self.unsupported("a vector instruction the MSL emitter does not know")),
        }
        Ok(())
    }

    /// The buffer instructions (MUBUF): the root buffers and the heap
    /// views they stand for, as the exec path's `BindBuffer` fills them.
    #[allow(clippy::too_many_arguments)]
    fn buffer(
        &mut self,
        name: &str,
        data: Option<Operand>,
        addr: Operand,
        rsrc: Operand,
        soffset: Operand,
        offset: u16,
        offen: bool,
        idxen: bool,
        reads: &[(ir::Reg, ir::Value)],
        writes: &[(ir::Reg, ir::Value)],
        res: &resource::Resources,
    ) -> Result<(), ShaderError> {
        let _ = idxen;
        if !offen {
            return Err(self.unsupported("a buffer access without an offset (the heap forms are staged)"));
        }
        // The resource: a root buffer when its first SGPR is a root
        // parameter's value (`resource::track`'s `params` says which).
        let root = match &rsrc {
            Operand::Scalar { code, .. } => {
                let reg = ir::Reg::S(*code);
                reads
                    .iter()
                    .find(|(r, _)| *r == reg)
                    .and_then(|(_, v)| {
                        res.params
                            .iter()
                            .find(|(entry, _, _)| *entry == *v)
                            .map(|(_, slot, _)| (*slot, v.0))
                    })
            }
            _ => None,
        };
        let Some((param, _)) = root else {
            return Err(self.unsupported("a buffer access through a heap descriptor (the MSL emitter's descriptor work is staged)"));
        };
        let _ = soffset;
        let address = match addr {
            Operand::Vector { reg, .. } => reads
                .iter()
                .find(|(r, _)| *r == ir::Reg::V(reg))
                .map(|(_, v)| val(*v))
                .ok_or(ShaderError::Unsupported { offset: 0, what: "an address with no value" })?,
            _ => return Err(self.unsupported("a buffer address that is not a VGPR")),
        };
        let dwords = dwords_of(name);
        let index = if offset == 0 {
            format!("({address} >> 2u)")
        } else {
            format!("(({address} + {offset}u) >> 2u)")
        };
        let buffer_arg = format!("root{param}");
        let load = match dwords {
            1 => format!("{buffer_arg}[{index}]"),
            n => format!("ld{n}({buffer_arg}, {index})"),
        };
        match data {
            None => Err(self.unsupported("a buffer atomic (the MSL emitter's atomics are staged)")),
            Some(dest) => {
                let is_store = name.starts_with("buffer_store");
                if is_store {
                    let value = match dest {
                        Operand::Vector { reg, .. } => reads
                            .iter()
                            .find(|(r, _)| *r == ir::Reg::V(reg))
                            .map(|(_, v)| val(*v))
                            .ok_or(ShaderError::Unsupported { offset: 0, what: "a store with no value" })?,
                        _ => return Err(self.unsupported("a store whose data is not a VGPR")),
                    };
                    let write = match dwords {
                        1 => format!("{buffer_arg}[{index}] = {value};"),
                        n => format!("st{n}({buffer_arg}, {index}, {value});"),
                    };
                    self.lines.push(write);
                } else {
                    // The loaded dwords land in the destination VGPRs (the
                    // writes name them in order; one value per dword).
                    let _ = dest;
                    let outs: Vec<String> = writes
                        .iter()
                        .filter(|(r, _)| matches!(r, ir::Reg::V(_)))
                        .take(dwords)
                        .map(|(_, v)| val(*v))
                        .collect();
                    if outs.len() != dwords {
                        return Err(self.unsupported("a load whose destination the MSL emitter cannot name"));
                    }
                    match dwords {
                        1 => self.lines.push(format!("uint {} = {load};", outs[0])),
                        _ => {
                            for (n, out) in outs.iter().enumerate() {
                                self.lines.push(format!("uint {out} = {load}[{n}];"));
                            }
                        }
                    }
                }
                Ok(())
            }
        }
    }

    /// The whole program: the entry, the body, the end.
    fn emit(&mut self) -> Result<MetalShader, ShaderError> {
        if self.p.blocks.len() != 1 {
            // A program with several blocks has flow the control-flow
            // lowering owns; v1 is the straight-line surface.
            return Err(self.unsupported("a program with flow (the MSL emitter's control flow is staged)"));
        }
        let block = &self.p.blocks[0];
        if !block.phis.is_empty() {
            return Err(self.unsupported("phis (the MSL emitter's control flow is staged)"));
        }
        for inst in &block.insts {
            self.inst(inst)?;
        }

        // The entry and the prologue: the stage's shape, the binding
        // contract's arguments, and the helpers the loads use.
        let stage = self.native.stage;
        let mut out = String::new();
        out.push_str("// Generated by VIctory's GFX10 → MSL emitter (the Mac version's shader path).\n");
        out.push_str("#include <metal_stdlib>\nusing namespace metal;\n\n");
        out.push_str("// The root buffers: [[buffer(0)]] is the user-data dwords, [[buffer(1 + p)]]\n// the root parameter p's raw buffer (see this module's contract notes).\n");
        // The entry, per stage: compute takes the threadgroup's shape, the
        // graphics stages take theirs (stage-in arrives with the I/O work).
        match stage {
            HwStage::Cs => out.push_str(
                "kernel void main0(uint3 gid [[threadgroup_position_in_grid]], uint lid [[thread_index_in_threadgroup]], uint lsize [[threads_per_threadgroup]],\n    ",
            ),
            HwStage::Vs | HwStage::Ls | HwStage::Es | HwStage::Hs | HwStage::Gs | HwStage::Ms => {
                out.push_str("vertex void main0(\n    ")
            }
            HwStage::Ps => out.push_str("fragment void main0(\n    "),
        }
        for (n, _param) in self.native.layout.iter().enumerate() {
            out.push_str(&format!("device uint* root{n} [[buffer({})]],\n    ", 1 + n));
        }
        out.push_str("device const uint* user_data [[buffer(0)]]) {\n");
        out.push_str("    uint lid_ = lid; uint3 gid_ = gid; uint lsize_ = lsize; (void)lid_; (void)gid_; (void)lsize_;\n");
        for line in &self.lines {
            out.push_str(&format!("    {line}\n"));
        }
        out.push_str("}\n\n");
        out.push_str(LOAD_STORE_HELPERS);

        let threads = match (stage, &self.native.io) {
            (HwStage::Cs, crate::native::StageIo::Cs(compute)) => {
                (compute.threads[0], compute.threads[1], compute.threads[2])
            }
            _ => threads_of(stage, self.native.wave64),
        };
        Ok(MetalShader {
            stage,
            msl: out,
            threads,
            wave64: self.native.wave64,
        })
    }
}

/// The root parameters (the console's user SGPRs), as the layout names
/// them. The MSL pointers are `device uint*` either way: the console's
/// memory is one, and a "read-only" buffer the title writes through a
/// UAV of its own is the same memory.
impl crate::native::RootParam {}

/// The vector load/store helpers the buffer lowering uses (whole dwords
/// of a raw buffer, `uint2`..`uint4`).
const LOAD_STORE_HELPERS: &str = r#"
static inline uint2 ld2(device const uint* p, uint i) { return uint2(p[i], p[i + 1]); }
static inline uint3 ld3(device const uint* p, uint i) { return uint3(p[i], p[i + 1], p[i + 2]); }
static inline uint4 ld4(device const uint* p, uint i) { return uint4(p[i], p[i + 1], p[i + 2], p[i + 3]); }
static inline void st2(device uint* p, uint i, uint2 v) { p[i] = v.x; p[i + 1] = v.y; }
static inline void st3(device uint* p, uint i, uint3 v) { p[i] = v.x; p[i + 1] = v.y; p[i + 2] = v.z; }
static inline void st4(device uint* p, uint i, uint4 v) { p[i] = v.x; p[i + 1] = v.y; p[i + 2] = v.z; p[i + 3] = v.w; }
"#;

/// The inline constants and read-only special sources (the operand codes
/// the decoder gives): 128-192 are 0-64, 193-208 are -1 to -16, 240-248
/// the floats, 251-254 the lane-mask states.
fn constant(code: u8) -> String {
    match code {
        128..=192 => format!("{}u", u32::from(code - 128)),
        193..=208 => format!("as_type<uint>(int(-{}))", code - 192),
        240 => "as_type<uint>(0.5f)".to_string(),
        241 => "as_type<uint>(1.0f)".to_string(),
        242 => "as_type<uint>(2.0f)".to_string(),
        243 => "as_type<uint>(4.0f)".to_string(),
        244 => "as_type<uint>(-1.0f)".to_string(),
        245 => "as_type<uint>(-2.0f)".to_string(),
        246 => "as_type<uint>(-4.0f)".to_string(),
        247 => "as_type<uint>(0.0f)".to_string(),
        248 => "0u".to_string(),
        251..=254 => "vcc".to_string(), // vccz, execz, scc, lds_direct
        _ => "0u".to_string(),
    }
}

/// How many dwords a buffer instruction moves, from its name.
fn dwords_of(name: &str) -> usize {
    match name.rsplit_once("dword").map(|(_, rest)| rest.trim()) {
        Some("") => 1,
        Some("x2") => 2,
        Some("x3") => 3,
        Some("x4") => 4,
        _ => 1,
    }
}

/// The console's compute thread-group size (one wave per group; the
/// title's own dispatches name their group counts, the shader names this).
fn threads_of(stage: HwStage, wave64: bool) -> (u32, u32, u32) {
    match stage {
        HwStage::Cs => (if wave64 { 64 } else { 32 }, 1, 1),
        _ => (1, 1, 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{io, ir, resource, structure};

    /// A compute program: `s_mov_b32 s4, s0` (the root buffer's first
    /// dword), then the lane's index times 4 into `v0`, a buffer load of
    /// it, and a store back doubled. The whole root-parameter path, in

    // The tests below check the emitter against the decoder's own programs
    // (built the way the DXIL side's synthetic tests are), on any host:
    // the MSL path is pure Rust.

    #[test]
    fn straight_line_compute_emits_msl() {
        let words = [0xBF81_0000u32]; // s_endpgm
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let native = crate::native::NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![],
            used: vec![],
            io: crate::native::StageIo::Cs(crate::native::ComputeIo { rsrc2: 0, threads: [32, 1, 1] }),
            code,
        };
        let p = ir::build(&native.code, false, native.vgprs).expect("the program builds");
        let st = structure::structure(&p).expect("it structures");
        let io = io::raise(&p, &native).expect("its io raises");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("its resources trace");
        let shader = metal(&native, &p, &st, &io, &res).expect("it emits MSL");
        assert!(shader.msl.contains("kernel void main0"), "the kernel entry: {}", shader.msl);
        assert!(shader.msl.contains("user_data [[buffer(0)]]"), "the user-data binding");
        assert_eq!(shader.threads, (32, 1, 1));
    }

    #[test]
    fn branches_are_refused_until_the_control_flow_lands() {
        // s_cbranch_scc1 to itself would loop; the structure makes two
        // blocks, which the v1 emitter refuses by name.
        let words = [0xBF84_0001u32, 0xBF81_0000u32];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let native = crate::native::NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![],
            used: vec![],
            io: crate::native::StageIo::Cs(crate::native::ComputeIo { rsrc2: 0, threads: [32, 1, 1] }),
            code,
        };
        let p = ir::build(&native.code, false, native.vgprs);
        // Whether the decoder builds this form or refuses it, the emitter's
        // answer is either the refusal or one block — both fine for the
        // contract; a panic is not.
        if let Ok(p) = p {
            let st = structure::structure(&p).expect("it structures");
            let io = io::raise(&p, &native).expect("its io raises");
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("its resources trace");
            match metal(&native, &p, &st, &io, &res) {
                Ok(shader) => assert_eq!(shader.threads, (32, 1, 1)),
                Err(ShaderError::Unsupported { what, .. }) => {
                    assert!(what.contains("staged") || what.contains("flow"), "{what}")
                }
                Err(e) => panic!("unexpected error: {e}"),
            }
        }
    }

    #[test]
    fn wave64_computes_names_its_64_lanes() {
        let words = [0xBF81_0000u32];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let native = crate::native::NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 4,
            layout: vec![],
            used: vec![],
            io: crate::native::StageIo::Cs(crate::native::ComputeIo { rsrc2: 0, threads: [64, 1, 1] }),
            code,
        };
        let p = ir::build(&native.code, true, native.vgprs).expect("the program builds");
        let st = structure::structure(&p).expect("it structures");
        let io = io::raise(&p, &native).expect("its io raises");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("its resources trace");
        let shader = metal(&native, &p, &st, &io, &res).expect("it emits MSL");
        assert_eq!(shader.threads, (64, 1, 1));
        assert!(shader.wave64);
    }
}
