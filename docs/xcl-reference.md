# XCL as a reference (no code included)

[XCL](https://github.com/xcl-dev/xcl) is a separate, older compatibility
layer for the same class of titles, licensed **GPL-2.0-only**. The Victory
fork family is **GPL-3.0-or-later**, so XCL code cannot be combined into
this program; what is lawful (and what fxceless already did) is to study how
XCL solves a problem and write a new fix in VIctory's own code. This file
records the techniques worth studying, with pointers to XCL's own
documentation, as a porting aid. Do not copy code from XCL into this tree.

## Techniques observed in XCL worth adapting

### 1. Wave64 console programs on 32-lane GPUs
XCL's `docs/wave64-on-wave32.md` documents the full scheme: one console
wave64 runs as **two hardware wave32s** of the same thread group; each
hardware wave takes the next 32 console threads from a groupshared counter
as it arrives; console lane = console thread % 64, half = bit 5. Scalar
values stay identical across both halves because every vector → scalar
instruction (masks, `v_readlane`, `v_readfirstlane`, DPP, `ds_swizzle`,
`v_permlane(x)16`, `ds_bpermute`) goes through a shared "read-lane-answer"
(`rla()`) exchange, and the two halves meet exactly where a value must be
whole-wave (ballot-style exchanges, with the exchange points listed per
operation in their table). The VIctory family already has a wave64-on-wave32
path with first-lane tables and permlane fixes (in this tree); XCL's
write-up is the most complete description of the execution-model invariants
and is the reference for hardening it.

### 2. Direct DXIL backend (no HLSL, no DXC at run time)
`docs/specs/2026-11-24-direct-dxil.md`: translate console RDNA2 programs
**straight to signed DXIL containers**, keeping the HLSL → DXC path only as
a per-shader fallback. Motivations: compile latency on cache misses (DXC
takes hundreds of ms to seconds and gigabytes of memory on large translated
programs), no dependency on the Windows SDK's `dxcompiler.dll`/`dxil.dll`,
exact control over float semantics (no implicit fast-math), much smaller
intermediate output. VIctory's emitter already produces DXIL through a
bitcode layer (`victory-shader/src/emit/bitcode.rs`); a direct-to-signed-
container path with a corpus-diff fallback is the natural next step for
shader compile time.

### 3. Debug-switch discipline
XCL's switch names suggest a cheap, always-available rendering forensics
kit: `XCL_DEBUG_MAGENTA` (show untranslated/missing bindings as magenta),
`XCL_DEBUG_NO_CULL`, `XCL_DEBUG_NO_STENCIL`, `XCL_DEBUG_LOD0` (force lowest
mip), `XCL_DEBUG_PS_EXPR`/`XCL_DEBUG_PS_SUB` (pixel shader instrumentation).
VIctory has `VICTORY_NULL_MAGENTA` on the DexNom side (backlog) and rich
target-value dumps in `capture.rs`; a matching one-switch visual forensics
set would speed up world-rendering bugs.

### 4. DirectStorage details
`XCL_DSTORAGE_PARALLEL_DECOMPRESS`, `XCL_DSTORAGE_BCPACK_FILL`,
`XCL_DSTORAGE_WORKERS`, `XCL_DSTORAGE_MEMORY_BUDGET_MIB`: explicit control
of parallel BCPack/zlib decompression workers and a memory budget for
DirectStorage staging. VIctory's `dstorage.rs` decodes in parallel already;
the budget knob and the BCPack fill path are the interesting parts.

### 5. Device-removed data (DRED)
XCL exposes `XCL_DRED` with the same shape VIctory's family ended up with
(`light`/`faults` forms); the family implementation in this tree already
covers it.

### 6. Coherent heaps and allocation swap
`XCL_COHERENT_HEAPS` / `XCL_COHERENT_MB` / `XCL_ALLOC_SWAP`: a mode where
title heaps live in coherent (CPU-visible) memory above a size threshold,
and an allocation-swap escape hatch. Worth measuring against the family's
upload/landing designs (`VICTORY_LAND*`, `VICTORY_HEAP_SYNC*`).

### 7. Replay and census tooling
`XCL_CONSOLE_LISTS` / `XCL_CONSOLE_LISTS_LOG` (record and replay the title's
own command lists), `XCL_CENSUS_*` (what the title uses, measured). The
family tree has `VICTORY_RECORD`/replay (7900XTX) and Belobug's texture
census (backlog); XCL's console-list replay is a coarser, cheaper capture
level that could slot below it.

## What XCL does that this tree deliberately does not

- XCL is GPL-2.0-only; nothing from it can be linked or copied here. All
  similarities must stay at the level of ideas, and even then should be
  re-derived from the behaviour of the title, as fxceless did.
- XCL's crate layout (`xcl` monolith vs the `victory-*` workspace) is a
  different structure; this tree keeps the workspace.

## Provenance note

The fxceless fork's README already records that XCL "was used as a reference
for how the same title behaves under another layer" and that "fixes
inspired by it were written anew in VIctory's code". That practice is what
this file continues.
