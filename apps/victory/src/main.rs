//! `victory`: the command-line front end.
//!
//! Every command reads the user's own files and writes only to stdout or to
//! the user's cache directory (outside the repository).

mod census;
mod inspect;
#[cfg(all(windows, feature = "diagnostics"))]
mod replay;
mod run;
#[cfg(windows)]
mod shader;
#[cfg(windows)]
mod translate;
#[cfg(windows)]
mod warm;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "victory",
    version,
    about = "Run an Xbox Series title natively on Windows"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
    /// Summarise one PE image: headers, sections, imports, TLS, build id.
    Inspect {
        file: PathBuf,
        /// List every imported function.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate the imports of every PE image under the given paths and
    /// show which ones our runtime covers. Defaults to the configured
    /// game and test-title directories.
    Census {
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs an import library describes.
    LibExports {
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Find shader containers in files or directories (also inside engine
    /// archives, if uncompressed) and report their layout.
    ShaderInfo {
        paths: Vec<PathBuf>,
        /// Print one line per container found and show why paths were skipped.
        #[arg(short, long)]
        verbose: bool,
        /// Also list the decoded native instructions (implies --verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Run every shader found (containers, SGD5 files) through the
    /// translator and report what it cannot handle yet.
    ///
    /// VICTORY_HOST_WAVE overrides the host wave width, including with --warm.
    /// VICTORY_HOST_MAX_WAVE is a compatibility alias. When both values are
    /// valid, VICTORY_HOST_WAVE takes precedence. Zero means unknown width.
    /// For ordinary translation, VICTORY_HOST_RDNA=1 selects RDNA float settings.
    Translate {
        paths: Vec<PathBuf>,
        /// Check emitted DXIL with dxil.dll's validator (`VICTORY_DXIL`,
        /// else the newest Windows SDK's).
        #[arg(long)]
        validate: bool,
        /// Also create a host D3D12 pipeline for each emitted shader.
        #[arg(long)]
        pipelines: bool,
        /// Print one line per program and outcome.
        #[arg(long)]
        list: bool,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
        /// Warm the run's shader cache: a file of shader hashes (the 16
        /// hex digits a run's log names a shader by, anywhere in a line);
        /// the containers with those hashes are translated into the
        /// cache and nothing else is done. Set `VICTORY_HOST_WAVE` and
        /// `VICTORY_VIEW_LIMIT` to what the run's log says of the host.
        #[arg(long)]
        warm: Option<PathBuf>,
    },
    /// Translate every shader found (as `translate` finds them) into the
    /// shader cache, so that no run has to: a few minutes, once per version
    /// of the translator. Translations an earlier build of the same version
    /// cached are made again, and those that came out different counted.
    /// In diagnostics builds, VICTORY_LOG=debug shows skipped paths.
    Shaders {
        #[command(flatten)]
        rays: RayOptions,
        paths: Vec<PathBuf>,
        /// Worker threads (default: every logical core).
        #[arg(long)]
        jobs: Option<usize>,
        /// Also write every shader that does not translate to this file,
        /// one line each: hash, where it was found, why.
        #[arg(long)]
        list: Option<PathBuf>,
    },
    /// Make the host pipelines of every pipeline the title ever created
    /// (runs with `VICTORY_PIPELINE_BOOK=1` write them down), so that the
    /// driver's cache on disk has them before a run needs one: once per change
    /// of the translator or the driver. Goes on where it was stopped.
    #[cfg(windows)]
    #[cfg(windows)]
    Warm {
        #[command(flatten)]
        rays: RayOptions,
        /// Processes at once (default: two thirds of the logical cores).
        #[arg(long)]
        jobs: Option<usize>,
        /// At most this many pipelines.
        #[arg(long)]
        limit: Option<usize>,
        /// Those made before too.
        #[arg(long)]
        again: bool,
        /// Only the pipelines earlier runs drew with.
        #[arg(long)]
        used: bool,
        /// (What the processes it starts are given.)
        #[arg(long, hide = true)]
        these: Option<String>,
    },
    /// Prepare, map and bind a title executable; with --execute, run it.
    Run {
        #[command(flatten)]
        rays: RayOptions,
        exe: PathBuf,
        /// What unimplemented imports do when called.
        #[arg(long, value_enum, default_value_t = Unimplemented::Trap)]
        unimplemented: Unimplemented,
        /// Disable host pass-through (everything must be implemented by us).
        #[arg(long)]
        strict: bool,
        /// Actually start the title. Without it, stop after binding.
        #[arg(long)]
        execute: bool,
        /// The console model the title sees (device type, memory).
        #[arg(long, value_enum, default_value_t = Console::SeriesX)]
        console: Console,
        /// Arguments for the title, after `--` (it reads the whole command
        /// line; a title that relaunches itself passes some).
        #[arg(last = true)]
        title_args: Vec<String>,
    },
    /// Run a captured frame's GPU work again (diagnostics builds; see
    /// docs/replay.md).
    #[cfg(all(windows, feature = "diagnostics"))]
    Replay(replay::Replay),
    /// Show the resolved configuration and check it.
    Config,
}

#[derive(clap::Args)]
struct RayOptions {
    /// Enable experimental ray tracing.
    #[arg(long)]
    rt: bool,
    /// Disable the ray structure builder, traversal, activation and hit resolve.
    #[arg(long)]
    no_rt: bool,
    /// Trace against the prebuilt world BVH without rebuilding dynamic geometry.
    #[arg(long, conflicts_with_all = ["rt", "no_rt"])]
    rt_static_bvh: bool,
}

impl RayOptions {
    fn selected(&self, preference: Option<bool>) -> Option<bool> {
        if self.no_rt { Some(false) } else if self.rt { Some(true) } else { preference }
    }

    /// The macOS twin: the same env shape, before any threads exist.
    #[cfg(target_os = "macos")]
    fn apply(&self, cfg: &victory_core::Config) {
        // SAFETY: the run path calls this before any threads exist.
        unsafe {
            if let Some(on) = self.selected(cfg.ray_tracing) {
                std::env::set_var("VICTORY_RAY_TRACING", if on { "1" } else { "0" });
            }
        }
    }

    #[cfg(windows)]
    fn apply(&self, cfg: &victory_core::Config) {
        if self.rt_static_bvh {
            // SAFETY: Windows supports setting the process environment across threads.
            unsafe { std::env::set_var("VICTORY_RAY_TRACING", "static-bvh") };
            return;
        }
        if !self.rt && !self.no_rt && std::env::var("VICTORY_RAY_TRACING").as_deref() == Ok("static-bvh") {
            return;
        }
        if let Some(on) = self.selected(cfg.ray_tracing) {
            // SAFETY: Windows supports updating the process environment even
            // when logging threads exist. Title-requested relaunches inherit it.
            unsafe { std::env::set_var("VICTORY_RAY_TRACING", if on { "1" } else { "0" }) };
        }
    }
}

#[cfg(test)]
mod ray_cli_tests {
    use super::*;

    #[test]
    fn normal_run_and_warm_keep_cli_precedence() {
        for (mode, expected) in [
            (vec![], Some(true)), (vec!["--rt"], Some(true)), (vec!["--no-rt"], Some(false)),
            (vec!["--rt", "--no-rt"], Some(false)), (vec!["--no-rt", "--rt"], Some(false)),
        ] {
            for verb in ["run", "warm"] {
                let args = ["victory", verb, "file"].into_iter().chain(mode.iter().copied());
                let cli = Cli::try_parse_from(args).unwrap();
                #[cfg(windows)]
                let rays = match cli.command { Command::Run { rays, .. } | Command::Warm { rays, .. } => rays, _ => unreachable!() };
                #[cfg(not(windows))]
                let rays = match cli.command { Command::Run { rays, .. } => rays, _ => unreachable!() };
                assert_eq!(rays.selected(Some(true)), expected);
            }
        }
        assert_eq!(RayOptions { rt: false, no_rt: false, rt_static_bvh: false }.selected(None), None);
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Unimplemented {
    Trap,
    Zero,
}

#[derive(Clone, Copy, ValueEnum)]
enum Console {
    SeriesX,
    SeriesS,
}

fn main() -> Result<()> {
    victory_core::logging::init("info");
    // The audio recorder `run` starts for `VICTORY_AUDIO_CAPTURE`.
    #[cfg(all(windows, feature = "diagnostics"))]
    if victory_hle::modules::audio::capture::child() {
        return Ok(());
    }
    let cli = Cli::parse();
    match cli.command {
        Command::Inspect {
            file,
            imports,
            exports,
        } => inspect::run(&file, imports, exports),
        Command::Census {
            paths,
            strict,
            missing,
        } => census::run(paths, strict, missing),
        Command::LibExports { lib, list } => inspect::lib_exports(&lib, list),
        Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        } => {
            #[cfg(windows)]
            let result = shader::run(paths, verbose || disasm, disasm);
            #[cfg(not(windows))]
            let result: Result<()> = {
                let _ = (&paths, verbose, disasm);
                Err(anyhow::anyhow!("shaderinfo's host side needs Windows (the MSL-side tool is staged)"))
            };
            result
        }
        Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
            warm,
        } => {
            #[cfg(windows)]
            {
                // `VICTORY_VIEW_LIMIT=<null slot>`: translate as on a host whose view heap is capped
                if let Some(n) = std::env::var("VICTORY_VIEW_LIMIT").ok().and_then(|v| v.parse().ok()) {
                    victory_shader::emit::set_view_heap_limit(n);
                }
                let wave = translate::host_wave::select(
                    std::env::var("VICTORY_HOST_WAVE").ok().as_deref(),
                    std::env::var("VICTORY_HOST_MAX_WAVE").ok().as_deref(),
                    |message| eprintln!("{message}"),
                );
                if let Some(file) = warm {
                    return translate::warm(paths, &file, jobs, wave);
                }
                translate::run(paths, validate, pipelines, list, jobs, wave)
            }
            #[cfg(not(windows))]
            {
                let _ = (&paths, validate, pipelines, list, jobs, warm);
                anyhow::bail!("the DXIL translate tool needs Windows (the MSL emitter runs in the GPU host)")
            }
        }
        Command::Shaders { rays, paths, jobs, list } => {
            #[cfg(windows)]
            return translate::precompile(paths, jobs, list, rays);
            #[cfg(not(windows))]
            {
                let _ = (&rays, &paths, jobs, list);
                anyhow::bail!("precompiling shaders needs Windows (the MSL cache is staged)")
            }
        }
        #[cfg(windows)]
        Command::Warm { rays: _, jobs, limit, again, used, these } => warm::run(jobs, limit, again, used, these),
        Command::Run {
            rays,
            exe,
            unimplemented,
            strict,
            execute,
            console,
            title_args,
        } => {
            victory_hle::runtime::set_title_args(title_args);
            run::run(&exe, unimplemented, strict, execute, console, rays)
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        Command::Replay(options) => replay::run(options),
        Command::Config => show_config(),
    }
}

fn show_config() -> Result<()> {
    let cfg = victory_core::Config::load()?;
    let status = |p: &Option<PathBuf>| match p {
        Some(p) if p.exists() => format!("{}", p.display()),
        Some(p) => format!("{}  (does not exist)", p.display()),
        None => "(not set)".to_owned(),
    };
    println!(
        "config file : {}",
        cfg.source
            .as_ref()
            .map_or("(none)".into(), |p| p.display().to_string())
    );
    println!("game_dir    : {}", status(&cfg.game_dir));
    println!("ray_tracing : {}", match cfg.ray_tracing { Some(true) => "on", Some(false) => "off", None => "individual stage settings" });
    println!("cache_dir   : {}", cfg.cache_dir.display());
    println!("data_dir    : {}", cfg.data_dir.display());
    for t in &cfg.test_titles {
        println!("test_title  : {}", status(&Some(t.clone())));
    }
    for p in cfg
        .game_dir
        .iter()
        .chain(&cfg.test_titles)
        .chain([&cfg.cache_dir, &cfg.data_dir])
    {
        if let Err(e) = victory_core::ensure_outside_repo(p) {
            println!("POLICY VIOLATION: {e}");
        }
    }
    Ok(())
}

/// Paths given on the command line, or the configured game + test titles.
pub(crate) fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let cfg = victory_core::Config::load()?;
    let all: Vec<PathBuf> = cfg.game_dir.into_iter().chain(cfg.test_titles).collect();
    anyhow::ensure!(
        !all.is_empty(),
        "no paths given and none configured (see victory.example.toml)"
    );
    Ok(all)
}
