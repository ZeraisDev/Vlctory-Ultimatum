# The Mac version (macOS port)

The tree's Mac version: the same compatibility layer, run on macOS with
Apple's Metal under it instead of host D3D12. This document says what
the Mac ports of the same title did, what this port does instead, how
the two are built, and what is wired versus staged — in the ledger
style the fork family keeps (`ATTRIBUTION.md`'s backlog).

## What the Mac ports of the title do (the research)

The title launched on November 19, 2026 for PlayStation 5 and Xbox
Series X|S; Rockstar has announced no Mac version. The Mac ports that
exist are community work, and they all take one shape: run the
*Windows* compatibility layer on macOS, inside a translation stack —

* **CrossOver (Wine)** hosts the Windows side of the compatibility
  layer, so its Win32 and D3D12 calls have somewhere to go;
* **Rosetta 2** runs the x86-64 of both the layer and the title's own
  code (which is x86-64, built for the console's Zen 2 CPU);
* **D3DMetal** (from Apple's Game Porting Toolkit) translates the
  layer's D3D12 onto Metal;
* on top of the XCL-shaped Xbox platform the layer itself supplies.

That is two translation layers on the way to the GPU (Wine for the
Windows shape, D3DMetal for the D3D12 shape). It works — the public
reports have the port reaching GPU tests on M5 Max hardware — and it is
the fastest route when the Windows tree already exists. Apple's own
Game Porting Toolkit documentation names the same stack as the
*first step* and the direct port as the goal: keep the game's content
pipeline, drop the Windows middleman, talk to Metal.

## What this port does

The direct path. The Mac version of this tree supplies the console
platform natively on macOS and translates the console's graphics onto
Metal, with nothing Windows-shaped in between:

```
 game assets ─────────────────► victory-pipeline + victory-game
                                        │  (pure, unchanged)
 game executable ─► victory-loader ────►│ title code (x86-64, Rosetta or native)
                    (macOS mmap stage)  │ imports
                                        ▼
                    victory-hle ── (macOS: window, memory, files by path)
                                        │ D3D12.X
                                        ▼
                    victory-gpu (metal) ─► Metal
                                        │ shaders at pipeline creation
                                        ▼
                    victory-shader (emit::metal) ── GFX10 → MSL
```

What changed per crate (everything else is the tree it was):

* **`victory-gpu`**: a `metal` module behind the same host seam the D3D12
  host sits behind. Device selection (`VICTORY_METAL_ADAPTER`), the
  command queue, the window (`NSWindow` + `CAMetalLayer`, its own
  thread, the frame line in the title), buffers and textures (storage
  mode `Shared` — the console's unified memory is Apple silicon's
  native shape, so the D3D12 side's copy engine disappears), pipelines
  from MSL, shared-event fences, and the command stream's core surface
  (draws, dispatches, clears, copies, uploads, present) encoded onto
  Metal's encoders.
* **`victory-shader`**: `emit::metal`, the GFX10 → MSL emitter, beside
  the DXIL emitter and sharing its translation stages (`ir`,
  `structure`, `io`, `resource`). Pure Rust, tested on every host the
  tree checks.
* **`victory-loader`**: the macOS mapping stage (`macos`) — the PE is
  mapped by hand (`mmap` the sections at the preferred base, apply the
  base relocations, protect each section, bind the imports to our
  runtime through the same `ImportResolver`), with the unimplemented
  imports' stubs emitted into an executable page, as `thunks` does on
  Windows.
* **`victory-hle`**: macOS twins for the areas that touched the host:
  `macos_xmem` (the 10 GiB title section as one `mmap` reservation, the
  `XMemAlloc` family over `posix_memalign`, and the title-memory reader
  the GPU side's waits register), `macos_lifecycle` (the title's
  `CreateWindowExW` lands on the Metal presenter's window).
* **`apps/victory`**: `victory run` on macOS goes prepare → map → bind →
  execute through the macOS stage, with the AVX2 requirement named where
  it cannot be met (see below).

## Building on macOS

macOS 13+, Rust (the toolchain `rust-toolchain.toml` pins). One-time step
before the first build — fetch the BCPack format tables, which the asset
policy keeps out of git ([docs/asset-policy.md](asset-policy.md)); a source
zip of this tree already carries them:

```sh
pwsh ./Initialize-FormatTables.ps1
```

Without them the build stops in `victory-formats` with a message naming
this step.

```sh
cargo build --release
```

The Metal host and the macOS loader compile for both Apple targets:

* `x86_64-apple-darwin` — the run target. An Intel Mac executes the
  title's x86-64 natively (with AVX2, which its CPUs have); on Apple
  silicon the same binary runs under Rosetta 2, which does not provide
  AVX2 — see the run section.
* `aarch64-apple-darwin` — the tools target (`victory census`,
  `inspect`, the MSL emitter's checks), and the whole tree type-checks
  for it as CI verifies.

Verification, here and in CI (`cargo xtask ci`, the `macos-check` job):

```sh
cargo clippy --workspace --all-targets --locked --target aarch64-apple-darwin -- -D warnings
cargo clippy --workspace --all-targets --locked --target x86_64-apple-darwin -- -D warnings
```

No macOS SDK is needed for those: they type-check without linking, the
way the Windows cross-check does on this tree's Linux CI.

## Running

```sh
cargo run --release -- run /path/to/the/title/package/game.exe --execute
```

The run needs a machine that gives the title's code AVX2:

* **Intel Mac**: runs natively, AVX2 present.
* **Apple silicon**: Rosetta 2 runs the x86-64 but has **no AVX**, and
  the title's Zen 2 code uses it. `victory run --execute` names this
  when it checks, and the honest ledger below keeps the item: an AVX2
  interpreter on the loader's fault path (or a translation pass in
  `victory-loader`, which already decodes console instructions) is the
  Mac version's largest open item. The GPU host, the window and
  present, the loader, the memory module and the HLE registry all work
  before it — `victory run` without `--execute` maps and binds the
  title, and the Metal window with its frame line is up from the
  title's device creation.

`victory-play` and `victory-warm` are Windows launchers; the macOS
launcher shape is a ledger item beside them.

## The knobs

Everything the Windows tree tunes stays opt-in, and the Mac version's
own switches follow the same rule:

* `VICTORY_METAL_ADAPTER` — which Metal device: index, name,
  `low-power`, `headless` (`victory config` lists the machine's).
* `VICTORY_METAL_SCALE` — the drawable's size as a factor of the
  window's points (default 1.0).
* `VICTORY_METAL_FRAMEBUFFER_ONLY=1` — faster present, no readback of
  the picture (captures and screenshots go without).
* `VICTORY_METAL_VALIDATE` — Metal's validation modes, as
  `VICTORY_D3D12_DEBUG` does on the other side.

## The ledger (wired versus staged)

Wired, with tests:

* the Metal host core: device, queue, window and present, buffers,
  textures, sampler words, pipelines from MSL, fences, the exec
  command surface (draws, dispatches, clears, copies, uploads,
  barriers as pass boundaries), the portable instruments
  (`submissions`, `now_ms`, `retire`, `name`, the failure reporter);
* the MSL emitter's straight-line surface (scalar and vector ALU,
  compares, selects, buffer load/store by root parameter, waits,
  barriers), tested with real GFX10 encodings on every host;
* the macOS loader: section mapping, relocations (DIR64 and HIGHLOW),
  per-section protection, IAT binding, stub pages, exports, the entry
  thread at the image's stack size, the signal-based crash reporter
  naming faults as `image+rva`;
* the macOS memory module: the section, the allocator, the reader;
* the run path and the CI checks (`xtask ci`, the `macos-check` job).

Staged, named so each can be picked up:

* **AVX2 for Apple silicon** — the run blocker (above);
* the D3D12.X object layer's call sites widened from `cfg(windows)` to
  the Metal host through the portable accessors (the object modules
  are D3D12-typed; each is one module of wiring, the way the fork
  family wired the present path after its merge);
* MSL: control flow (branches, phis — `structure`'s per-lane forms to
  `if`/`for`), heap-descriptor accesses and the waterfall forms, image
  sample/atomics, exports and stage I/O;
* static TLS and PE unwind registration (Rosetta's unwinder does not
  read `.pdata`; the crash reporter names the image without a stack
  walk until then);
* the title's allocator hooks and the page-alias remap
  (`mach_vm_remap`), the remap/protect watch instruments;
* the drive mounts (`files`), the text-entry dialogs (`xgameui`),
  the launcher binaries, the shader cache on disk (`newLibraryWithSource`
  compiles at creation), input (GameController for pads, the window's
  events for keyboard and mouse), audio output (the decoder is
  portable; the sink is CoreAudio's to wire);
* `victory-play`/`victory-warm` on macOS, the diagnostics instruments
  (captures, DRED's twin — Metal's own validation and command-buffer
  error reporting), the replay tooling.

Each item says its shape in the module that will take it; the count
moves as the Windows tree's own backlog does.
