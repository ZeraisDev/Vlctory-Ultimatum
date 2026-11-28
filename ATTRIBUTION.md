# Attribution

VIctory-Ultimate merges the work of several forks of
[Marvisak/VIctory](https://github.com/Marvisak/VIctory) (GPL-3.0-or-later)
into one tree, on top of upstream `main` at `63bcca4` (2026-11-26).

Every fork below is GPL-3.0-or-later, so the combined work stays
GPL-3.0-or-later. **XCL** (GPL-2.0-only) was used as a technical reference
only; no XCL code is in this repository — see
[docs/xcl-reference.md](docs/xcl-reference.md).

Merged (head commits at the time of the merge; the table reflects the
second round, 2026-11-26):

| Fork | Head | Base on upstream main |
|------|------|----------------------|
| Marvisak/VIctory (upstream) | `63bcca4` | — |
| avatarmanz/VIctory-7900XTX | `722c0e1` | `ffe310e` (2026-11-24) |
| fxceless/victory-fork | `f6a09d3` | `ffe310e` |
| uiliannn/VItoriaBr | `1361e19` | `ffe310e` |
| Belobug/VIctory-Belobug-AMD | `4f62c2a` | `8e79c80` (2026-11-24) |
| DexNom/VIctory | `64bd58f` | `940d32f6` |
| codec-d/cool_fox | `f4b48ad` | `ffe310e` |

`codec-d/cool_fox` was taken down on GitHub after the first round; the
merge reads it through the mirror at
`https://git.gtahub.st/github/codec-d--cool_fox` (its head matches the
community mirrors of it, `f4b48ad`). `Zettrox/ztrx` was private at merge
time and is not included.

## How the merge was made

The forks form a family: 7900XTX already carried real git merges of
fxceless and VItoriaBr plus cherry-picked Belobug bits; VItoriaBr already
carried fxceless up to twenty commits before its head. The first round
merged 7900XTX → fxceless → VItoriaBr → Belobug → DexNom in that order so
that shared history deduplicated itself. The second round brought every
fork's updates again, plus the new codec-d/cool_fox (first its AMD-safe
parts through 7900XTX's own eval, then its full head through the gtahub
mirror), and re-ported onto the kept core the round-2 features the
first round's coherence choices had left on the table (fxceless's merge
race, ask cache and changed-list work; dexnom's external hooks). Where
two forks had evolved the same subsystem differently, the more integrated
family side was kept and the fork's new machinery was grafted onto it
(see "Coherence decisions"). The result type-checks for
`x86_64-pc-windows-gnu` with and without the `diagnostics` feature,
including tests.

## What came from where

### Upstream (Marvisak/VIctory, newest)
- The whole base: loader, runtime services, D3D12 back end, shader
  recompiler, tests, CI.
- Newest upstream work that no fork had yet: the FidelityFX upscaler loading
  path (`VICTORY_FIDELITYFX_DIR`, `modules::fidelityfx`), DualSense and
  DualSense Edge over HID, password-capable text entry, the allocator
  refusal reports, `miniz_oxide`-based decoding, `external` host access
  module, depth bounds test reaching the host (#158), null shader view alias
  rules, f16 inline constant decoding (#2493), guarded scalar writes killing
  stale SGPRs (#2468), straddling memory write lookups (#2484).

### avatarmanz/VIctory-7900XTX (the family core)
- Per-slot descriptor locks (the single heap lock cost 5.6 % of recording
  threads' time), raw view twins, dynamic slots, view heap limit probing.
- A pipeline a list binds again is not kept and named again, roots copied
  into scratch, a root constant buffer not 256-byte aligned copied once
  per list (from Belobug 84ea9c12 / 92d353f8 by romainhedouin).
- Heaps' records copied as bytes and compared on several threads; pages read
  once; empty slots left alone.
- The shader `VICTORY_SHADER_OPT` passes, scalar buffer loads four dwords
  wide, `v_permlane16`/`v_permlanex16` console-lane fixes, POPS as
  rasterizer-ordered views, wave64-on-wave32 lowering with first-lane
  tables, seed cycle proofs, stable LDS for uniform first-lane values.
- Timeline instruments, `VICTORY_RECORD` frame recording, replay captures
  (`docs/replay.md`), the book/faultbook/popwatch diagnostics, `bench`
  micro-tests, `cargo xtask ci`.
- Belobug's AMD fixes it carried: thin LTO and more (see Belobug below for
  what did and did not ride along).

### fxceless/victory-fork (newest commits)
- Device-removed data in two cheaper forms (`VICTORY_D3D12_DRED=light|faults`)
  and the removal report saying what the runtime answered.
- Constant buffer views capped at 64 KiB, the most the host takes (PR #911).
- A list's fills of under 256 bytes copied in place
  (`VICTORY_FILLS_PLAIN=1|alt`).
- Refreshes of host copies answered by lock-free bits of their blocks
  (`VICTORY_LIGHT_REFRESH=1|alt`).
- The process's, PC's and card's memory at a device removal; a line a second
  with the card's peak use; what Present answered.
- The heap sync serialised by one `SYNCING` mutex at a time.
- Round 2: the texture pass on its own thread (`VICTORY_HEAP_WORKER`),
  a draw's stages sharing the tables they make afresh
  (`VICTORY_TABLE_STAGES`), the card's copies synced in batches
  (`VICTORY_CARD_SYNC_BATCH`), notes about unmapped blocks kept until
  told (`VICTORY_ABSENT_MS`, `VICTORY_ABSENT_ONCE`), the 64-thread hash
  made opt-in (`VICTORY_CARD_HASH_WIDE`), changed card copies from a list
  (`VICTORY_CARD_CHANGED_LIST`) and the changed-run walk
  (`VICTORY_CHANGED_RUNS`).
- `victory translate --warm <file>` warm-from-list (kept as
  `translate::warm_file`), `VICTORY_VIEW_LIMIT`, `VICTORY_HOST_WAVE`
  translation-time switches.
- Staged, in the tree as whole modules whose present- and submit-path
  calls did not survive the family merge (see the backlog): the corner
  box of fxceless's own with its machine-load meters (`fpsbox`, `stats`,
  the card meter feeding both boxes), the picture's frame-rate readout
  (`readout`, `VICTORY_FPS`), the second queue, and the plain-copy and
  copy-back instruments. This tree's corner box is the family's
  diagnostics panel; the frame rate is in the window caption.

### uiliannn/VItoriaBr
- POPS pixel shaders lowered as rasterizer-ordered UAVs (fxceless #215) and
  a synthetic test — carried through 7900XTX.
- Divergent FP16 wave64 reductions on wave32 hardware (#93),
  `v_permlane16`/`v_permlanex16` asking for the console's lanes (#79).
- `Layout::bytes_from` for partial mip-tail detiling (myokex c3723f3,
  GPL-3.0) — the formats side of this is in; see the backlog for the
  resource side.
- `cargo xtask ci` runs what the CI workflow runs (#77), strict test mode,
  the Portuguese documentation set in `docs/`.

### Belobug/VIctory-Belobug-AMD
- Carried through 7900XTX: thin LTO; a root constant buffer not 256-byte
  aligned copied into scratch once for the draws of a list; a pipeline a
  list binds again not kept and named again.
- The RX 9070 XT line (its `rx9070xt` branch), grafted onto the family
  core as one consistent diff: the magenta filter over memory the title
  never wrote, VRAM eviction under pressure, the keep-shown guard over
  retired copies, and the lock-free shader-compiler VEH.
- Still **not yet ported**: the rest of its AMD focus (sky-following
  ambient light, texture census, LOD clamp, refused pipeline dumps) — see
  the backlog.

### codec-d/cool_fox
The most recent of the family forks (its head is a week newer than
7900XTX's); read through the gtahub mirror after GitHub took the
original down.
- NVIDIA Wave32 lowering for the BVH prefix scans, LDS flag regions,
  tiled cascade shadows and the builder programs (some through 7900XTX's
  own PRs, the rest through cool_fox).
- RTX 5090-class fidelity paths and the 32 GB residency budgets
  (`VICTORY_CARD_BUFFERS_MIN_KB`, `VICTORY_CARD_WINDOWS_MB`).
- The Series S two-plane compose fix (with xtx7900's `VICTORY_PLANES`
  gating kept) and the 72-byte-stride black-screen fix.
- Fallback heaps when the card's memory is short, bindless refresh scope,
  the pareto-residency Windows build notes (its docs live in
  [docs/README-coolfox.md](docs/README-coolfox.md)).
- Its kernel round-2, which the merge had left with the family's
  `kernel.rs` kept, and which issue #1 on the published copy traced to an
  early crash: the title's own argv (`__p___argc`/`__p___argv`, so the
  CRT does not read ours), `rpcrt4.dll`'s GUID calls (`UuidCreate`,
  `UuidFromString`, refused whole otherwise), the thread-priority clamp
  (`SetThreadPriority`; `VICTORY_TITLE_PRIORITIES=0` as the title sets
  them), and the null-safe title buffers in `GetModuleFileName`.
- Its AMD-safe parts (two-plane compose, TablePlan, the barrier fix) came
  in first through 7900XTX's eval merge; the residency, fallback-heaps and
  XMA-refill switches are gated off by default, as upstream had them.

### DexNom/VIctory
- The experimental ray-tracing preview: ray structure building restored,
  guest shader writes tracked precisely, pixel quad sampling repaired, ray
  buffer views grown, sparse textures recovered, voxel visibility shader
  recovered when a wave64 mask is restored from scalar copies, City texture
  streaming improved, Radeon shadow pipelines recovered, 40 shader variants
  restored and integer-target blending repaired.
- `victory-play` and `victory-warm` helper binaries, the Windows setup
  scripts, `BENCHMARK.md`, the offline pipeline warm-up
  (`victory_gpu::pipeline::warm`).
- The two-line debug HUD (`VICTORY_DEBUG_HUD`) — staged: the module is in
  and compiles, its caption call was lost with the family merge (see the
  backlog).

## Coherence decisions

Where two forks evolved the same subsystem incompatibly, one side was kept
whole so the tree compiles and behaves coherently:

- **The shader emit layer (victory-shader) and the GPU core (victory-gpu)
  are the 7900XTX family versions** — the integrated fxceless + VItoriaBr +
  day/shaders lineage that the rest of the tree calls into. Upstream's
  post-`ffe310e` rewrites of these crates (the `range`/`structured` split,
  the `Kept`/marks/strides descriptor design, the refactored meet/decides)
  are **superseded here by the family versions**; their newest isolated
  correctness fixes are listed above under Upstream where they could be
  kept.
- **The View enum of the shader tests is the union**: `Cube` carries its mip
  count (family) *and* the `Mipped`/`MippedCube` variants (upstream) exist.
- **DRED is exposed both ways**: the `Dred` enum with `dred_mode()` (fxceless)
  and the `dred_on()`/`dred_light()`/`dred_faults()`/`dred_any()` helpers.
- `victory-loader`'s console instruction decoder is the 7900XTX version
  (write-site analysis, `jump`/`near`/`STUBS_LEN`).
- `victory-hle`'s audio/xmem/xgameui/d3d12x are the family versions, with
  upstream's fidelityfx module and its `windows` dependency grafted in.

## Identified but not yet ported (the backlog)

Each item names the commit that has it; porting means adapting it onto the
coherent base above, not copying blindly.

- **VItoriaBr texture-pipeline ports (myokex)**: `VICTORY_TEXTURE_HEAPS` and
  `VICTORY_STAGING_BLOCKS` (5668b8b), `VICTORY_TABLE_BUFFERS` and
  `VICTORY_SYNC_NULL_SKIP` (8c0758d), `VICTORY_HEAP_RESCAN_FRAMES` (5a84eb4),
  `VICTORY_MERGE_ON_CARD` (9ceb7e7), `VICTORY_TEXTURE_IDLE_MS`. These
  rework `resource.rs`/`texture.rs`/`draw.rs`/`shadow.rs` together; the
  formats-side detiling from the same series (081a89d) *is* in.
- **fxceless**: `VICTORY_STEP_INDEX` (84c5dc0), the draw-side wiring of
  `VICTORY_INDIRECT_GATHER` windows (fxceless `085ee7c` era),
  `VICTORY_STAGING_POOL`, `VICTORY_HEAP_LOCKS` (5d659e0: the fork's
  rebase onto trustno1-coder/VIctory-NVIDIA dropped it, and this tree
  follows the rebase; its sibling switch for the shared tables is in).
  The fork's older runs and logs call the changed-run walk that is in now
  `VICTORY_MERGE_RUNS`.
- **Belobug**: the ambient light that follows the sky by default and reads
  `VICTORY_AMBIENT_FILE` (e48eb83, 705a2d0, 4f62c2a), the least level of
  detail a view may hold / `VICTORY_LOD_CLAMP` (5d7bd16), the placed-texture
  census (`VICTORY_TEXTURES`, `VICTORY_TEXTURE_MAX`, f1ba837), refused
  pipeline shader dumps (`VICTORY_DUMP_REFUSED`, c28201f),
  `VICTORY_HOIST_CLAMPS` (ccab973), `VICTORY_SHADER_HASHES` (2f3c4b2),
  `VICTORY_KEEP_RETIRED` (eedd372), `VICTORY_SNAP`, `VICTORY_AROUND`,
  `VICTORY_HAIR`, `VICTORY_ACCC`, clean-up passes over
  translated shaders (ae75a66), the screen probes' ray program left out
  without rays (6986a57). (The RX 9070 XT line's magenta filter, VRAM
  eviction, keep-shown guard and compiler VEH are in now — round 2.)
- **DexNom**: `VICTORY_PLANE_NOW` and the City streaming refinements
  (5f4c3df — its shader-side parts need the family emit layer adapted),
  `VICTORY_ENTER_ON_FILE`, `VICTORY_MOVEMENT_FILE`, `VICTORY_CAPTURE_MENUS`,
  `VICTORY_PARALLEL_PRELUDES`, `VICTORY_SHALLOW_WATER_SHADER`,
  `VICTORY_NULL_MAGENTA`. (Its external hooks for `fidelityfx` are in
  now — round 2.)
- **7900XTX**: the render-target bind cache its README calls
  `VICTORY_BIND_CACHE` — none of the family sources this tree integrated
  reads the switch (the fxceless rebase lineage they came through sets the
  targets on every `OMSetRenderTargets`); see `State::set_targets`.
- **The staged instruments of the fork union**: whole modules that are in
  the tree, compile, and are not wired — fxceless's corner box (`fpsbox`
  with `stats`; the card meter is wired and feeds the frame line), the
  frame-rate readout drawn into the picture and the two-line window HUD
  (`readout`, `debug_hud`), the second queue (`queue2`; its frame line
  runs), the plain-copy and copy-back instruments (`plaincopy`,
  `backreads`), the driver watch (`drvwatch`) and the dispatch spread
  (`spread`). Their call sites lived in host and present paths the family
  core replaced; porting them means adapting each call, not copying.
  Their dead-code warnings are allowed in `victory-gpu` (and only there)
  until each is wired or taken out.
- **Upstream's newest gpu-crate rewrites** noted under Coherence decisions,
  where the family side was kept instead.

## Individual credits recorded by the forks

- **myokex/victory-amd** (GPL-3.0): the guard over every view of a memory
  page (adapting Spexivus's PR #115, joroyt's correction and part of
  tightfall's VIctory #1122); the read-beside fix for kernel reads into
  title memory is by **Joshua Odom**; texture heaps / staging blocks /
  table buffers / partial mip-tail detiling.
- **martindevbr**: the card compare hashing a piece with a group of 64
  threads (fxceless PR #1014).
- **romainhedouin** (Belobug 84ea9c12, 92d353f8): root constant buffers
  into scratch; pipeline re-bind skip.
- **ZJOU** (acf478b8): render targets not set again.
- **triippywhale**: the AMD view-heap clamp branch (taken by VItoriaBr).
- **ivall/xcl** and contributors (GPL-2.0-only): reference for how the same
  title behaves under another layer; fixes inspired by it were written anew
  in VIctory's code by fxceless.

## The Mac version

The macOS port (`metal` in `victory-gpu`, `emit::metal` in
`victory-shader`, `macos` in `victory-loader`, the `macos_*` twins in
`victory-hle`, and the run path's macOS arms) is this tree's own work,
written for it; it takes no code from the community Mac ports of the
title, which it credits as the prior art it learned the platform's
shape from (their stack — CrossOver, Rosetta 2, D3DMetal over XCL — is
described in `docs/macos-port.md` as the research it follows). Apple's
objc2 Rust bindings (MIT/ORZC-1.0) carry the Metal and AppKit calls;
they are dependencies, not vendored code. See
[docs/macos-port.md](docs/macos-port.md) for the design and its ledger.
