# VIctory-Ultimate

A union of the VIctory fork family: the newest upstream
[Marvisak/VIctory](https://github.com/Marvisak/VIctory) with the progress of
six forks merged into one tree — **avatarmanz/VIctory-7900XTX** (itself an
aggregator of fxceless and VItoriaBr), **codec-d/cool_fox** (RTX 5090
fidelity, NVIDIA Wave32 lowering, 32 GB residency budgets; mirrored at
git.gtahub.st), **fxceless/victory-fork**, **uiliannn/VItoriaBr**,
**Belobug/VIctory-Belobug-AMD** (including its RX 9070 XT branch) and
**DexNom/VIctory** (ray-tracing preview work) — plus everything newer from
upstream itself.

cool_fox also published a prebuilt Windows x64 build (the pareto-residency
profile: Series S and the RTX-tested residency settings, its shader cache
under `%LOCALAPPDATA%\VIctory\cache-pareto`, `VICTORY_CACHE_DIR` moves it).
From source, build as below; the fork READMEs in `docs/` keep each project's
own run instructions and measurements.

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's
developer or publisher.

Licensed **GPL-3.0-or-later** (see [LICENSE](LICENSE) and
[ATTRIBUTION.md](ATTRIBUTION.md)). Every fork merged here is GPL-3.0-or-later;
[XCL](https://github.com/xcl-dev/xcl) (GPL-2.0-only) was studied as a
*reference only* — no code from it is included (see
[docs/xcl-reference.md](docs/xcl-reference.md)).

## What this is

A compatibility layer that runs an Xbox Series X|S title natively on Windows
from files the user supplies: the title's x86-64 code runs unchanged in our
process, and this project supplies the Xbox/GDK platform underneath and
translates the console's data and shaders (D3D12.X / GFX10 → D3D12 / DXIL).
See [docs/architecture.md](docs/architecture.md).

## Status

Work in progress, like every fork it builds on. On the machines the forks
tested: menus at 30 fps, saves work, and the open world renders (lit, with
textures, water and sky). The 7900XTX fork measured about 19 fps on a city
street with its renderer patches on (from 13-17 fps before them, 280 ms three
days earlier still); cool_fox brings the same goal to RTX 5090 / 32 GB RAM
machines with NVIDIA Wave32 lowering and residency budgets. The game's
ray-traced indirect light does not run as shipped; DexNom's experimental RT
preview and a sky-following stand-in are the options. See each fork's README
([7900XTX](docs/README-7900XTX.md), [fxceless](docs/README-fxceless.md)) and
[ATTRIBUTION.md](ATTRIBUTION.md) for what each contributed and where each was
tested.

## Building

Windows 10/11 x64, Rust (MSVC toolchain, see `rust-toolchain.toml`):

```powershell
cargo build --release
```

A diagnostics build (extra instruments: captures, DRED, profiling,
frame logs):

```powershell
cargo build --release --features diagnostics
```

`victory-play` and `victory-warm` (from the DexNom work) are helper binaries
built alongside `victory`.

On Linux, `cargo check --target x86_64-pc-windows-gnu` type-checks the whole
workspace (that is how this tree is verified without a Windows host).

## The knobs

Everything the forks tuned stays opt-in through `VICTORY_*` environment
variables (see each fork's README for its own list; `victory config` shows
the resolved configuration). The main ones:

- The frame rate and frame time show in the window's caption every second;
  `VICTORY_PANEL` (diagnostics builds; F3 shows and hides it) puts the
  run's numbers on the picture itself. Belobug's `VICTORY_FPS` readout and
  DexNom's two-line `VICTORY_DEBUG_HUD` are staged: whole modules whose
  present-path calls were lost with the family merge (see ATTRIBUTION.md's
  backlog)
- `VICTORY_PORT_CONSTANTS`, `VICTORY_PORT_DESCRIPTORS` — the 7900XTX
  renderer patches: the title's constants heap read in place, descriptor
  stores patched to report what they write (off while tested)
- `VICTORY_FRAME_INTERVAL_MS` — frame-rate unlock: our pacing and the
  title's own 30 fps target patched to match (7900XTX, off by default)
- `VICTORY_PLANES` — two-plane present compose (Series S second plane;
  cool_fox lineage, on by default in the 7900XTX line, `=0` turns it off)
- `VICTORY_D3D12_DRED=light|faults` — cheap device-removed data (fxceless)
- `VICTORY_ACTIVATE_RAYS`, `VICTORY_RT_RESOLVE` — experimental ray-tracing
  preview paths (DexNom)
- `VICTORY_FIDELITYFX_DIR` — run the title's FidelityFX upscaler on the PC
  GPU (upstream)
- `VICTORY_DXIL` — DXIL validator for `victory translate --validate`

## What is in from each side

- **Upstream (Marvisak/VIctory @ 63bcca4, 2026-11-26)**: the loader, runtime
  services, D3D12 back end, shader recompiler and its newest correctness
  fixes; FidelityFX upscaler loading; DualSense over HID; text-entry dialogs
  with passwords.
- **7900XTX (avatarmanz)**: the integrated family core — per-slot descriptor
  locks, raw view twins, bind cache, render targets not re-set, roots in
  scratch, wave64-on-wave32 lowering, timeline instruments, replay captures;
  newly: the triage of its 33 pull requests (thread placement on dual-CCD
  X3D Ryzens, pipeline-worker tracing, shader-info file scans, workspace
  Clippy fixes), the frame-rate unlock, and the AMD-safe parts of cool_fox
  evaluated in (two-plane compose, TablePlan, the barrier fix; residency,
  fallback heaps, XMA refill behind switches, off).
- **cool_fox (codec-d)**: NVIDIA Wave32 lowering ported in full, RTX 5090
  fidelity (smooth movie-plane uploads, XMA audio fixes), 32 GB RAM
  residency budgets and the pareto-residency build, the Series S two-plane
  black-screen fix, speculative staging scoped to bindless heaps; the
  kernel round-2 (the title's own argv, `rpcrt4`'s GUID calls, the
  thread-priority clamp, null-safe `GetModuleFileName` buffers) after
  issue #1.
- **fxceless**: DRED in two cheap forms, constant buffer views capped at
  64 KiB, fills under 256 bytes copied in place, light refresh answered by
  lock-free bits, card buffers, WARP device caching, `VICTORY_D3D12_DEBUG`;
  newly: the texture pass on its own thread (+40 % world frames at the
  boat), diagnostics runs 300-309, `VICTORY_HEAP_WORKER`,
  `VICTORY_TABLE_STAGES`, `VICTORY_CARD_SYNC_BATCH`.
- **VItoriaBr**: POPS pixel shaders as rasterizer-ordered views,
  `v_permlane16` lane fixes, FP16 wave64 reductions on wave32 hardware,
  partial mip-tail detiling (`Layout::bytes_from`), the 2-line HUD lineage,
  `cargo xtask ci`; newly: the second present plane composed and
  `VICTORY_DYNAMIC_SLOTS` on a capped view heap (both ported from
  trustno1-coder/VIctory-NVIDIA), table UAV writeback skipped when the
  store names another descriptor.
- **Belobug-AMD (via 7900XTX)**: thin LTO, root constant buffers copied into
  scratch once per list, pipelines not kept and named again on re-bind, AMD
  Radeon-focused fixes; newly, from its RX 9070 XT branch: the magenta
  filter fix, VRAM eviction, the keep_shown guard, a lock-free compiler VEH.
- **DexNom**: the experimental ray-tracing preview (ray structure building,
  pixel quad sampling, sparse texture recovery, voxel visibility shaders),
  `victory-play` / `victory-warm`, the material readback test isolation;
  newly: the RayTime naming and its NVIDIA test-mode documentation.

The complete per-feature mapping, with the commits each item came from and
the list of identified-but-not-yet-ported work, is in
[ATTRIBUTION.md](ATTRIBUTION.md).

## Repository layout

- `crates/victory-loader` — PE loading, crash handling, console instruction
  decoding
- `crates/victory-gpu` — D3D12.X on host D3D12: resources, descriptors,
  command lists, pipelines, textures, the debug HUD
- `crates/victory-shader` — GFX10 → DXIL recompiler (IR, lowering, emission,
  BVH intersection tests)
- `crates/victory-hle` — the Xbox system API surface (kernel, files, audio,
  input, storage, UI)
- `crates/victory-formats`, `crates/victory-game`, `crates/victory-pe`,
  `crates/victory-pipeline`, `crates/victory-core` — data formats, title
  specifics, PE internals, the pipeline library, configuration
- `apps/victory` — the `victory` command and its helper binaries
- `docs/`, `diagnostics/` — documentation and recorded diagnostic runs
- `xtask/` — `cargo xtask ci` and policies

## Credits

This tree stands on **Marvisak/VIctory** and its contributors, and on the
work of the fork authors — **avatarmanz**, **codec-d**, **fxceless**,
**uiliannn**, **Belobug**, **DexNom**, and the people they credit (myokex,
martindevbr, romainhedouin, ZJOU, triippywhale, Spexivus, joroyt,
tightfall, Joshua Odom, trustno1-coder, Geckomacabre, cxy0072019-sketch,
and others listed in [ATTRIBUTION.md](ATTRIBUTION.md)).
