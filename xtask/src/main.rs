//! Repository maintenance. Run with `cargo xtask <command>`.

mod cpu;
mod perf;
mod policy;
mod posfetch;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "xtask")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Enforce the asset policy: the repository holds only small text files
    /// we wrote. Checks tracked and untracked-but-not-ignored files.
    Policy {
        /// Check only what is staged for commit (used by the pre-commit hook).
        #[arg(long)]
        staged: bool,
    },
    /// Point git at .githooks/ so every commit runs the policy check.
    InstallHooks,
    /// Write the shader model 6.10 variants of the replacement shaders that
    /// read hit triangles' positions from the layer's copies (`.views` with
    /// `positions`): FROM is `<ARTIX_SHADERS_DIR>/replace`, TO
    /// `<ARTIX_SHADERS_610_DIR>/replace` (`ARTIX_RT_POSITION_FETCH`).
    Posfetch610 { from: PathBuf, to: PathBuf },
    /// Summarise a harness run folder: warm-part fps and frame ms, CPU
    /// breakdown, top GPU pipelines, RT, memory, switches, warnings.
    /// RUN is a folder or a tag fragment looked up under the harness runs
    /// folder (DILIH_RUNS_DIR, default ~/xcl-harness/runs; newest match).
    PerfReport {
        run: String,
        /// Seconds from the start of the log where the warm part begins.
        #[arg(long, default_value_t = 120.0)]
        from_secs: f64,
        /// Markdown output (the default).
        #[arg(long)]
        md: bool,
        /// JSON output.
        #[arg(long)]
        json: bool,
        /// Also show fields that stayed 0.
        #[arg(long)]
        all: bool,
    },
    /// Which functions the CPU time goes to, per thread group: the file of a
    /// run made with ARTIX_CPU_SAMPLE (README "Profiling").
    /// RUN is that file, or a run as in perf-report.
    CpuReport {
        run: String,
        /// The executable sampled, if it is no longer where it was (its .pdb
        /// beside it).
        #[arg(long)]
        exe: Option<PathBuf>,
        /// Functions listed per group.
        #[arg(long, default_value_t = 25)]
        top: usize,
        /// Only: who calls the functions whose name holds this text.
        #[arg(long)]
        who: Option<String>,
        /// Only: the source lines the samples in the functions whose name
        /// holds this text lie at.
        #[arg(long)]
        lines: Option<String>,
    },
    /// Compare two runs: every metric side by side, sorted by the size of the
    /// change, plus the switch and commit differences.
    PerfDiff {
        a: String,
        b: String,
        #[arg(long, default_value_t = 120.0)]
        from_secs: f64,
        #[arg(long)]
        md: bool,
        #[arg(long)]
        json: bool,
        /// Show every row instead of the 40 largest changes per section.
        #[arg(long)]
        all: bool,
        /// Repository for the commit log (default: this workspace).
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// One line per run (time, tag, commit, fps, CPU prep, GPU busy).
    /// RUNS are folders, globs over the last path component (`'*AO1*'`
    /// looks in the harness runs folder) or a folder of runs.
    PerfTrend {
        #[arg(required = true)]
        runs: Vec<String>,
        #[arg(long, default_value_t = 120.0)]
        from_secs: f64,
        #[arg(long)]
        md: bool,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    let root = workspace_root();
    match Cli::parse().command {
        Cmd::Policy { staged } => policy::run(&root, staged),
        Cmd::PerfReport {
            run,
            from_secs,
            md,
            json,
            all,
        } => perf::report(&run, from_secs, perf::Format::pick(md, json), all, &root),
        Cmd::CpuReport {
            run,
            exe,
            top,
            who,
            lines,
        } => cpu::report(&run, exe.as_deref(), top, who.as_deref(), lines.as_deref()),
        Cmd::PerfDiff {
            a,
            b,
            from_secs,
            md,
            json,
            all,
            repo,
        } => perf::diff(
            &a,
            &b,
            from_secs,
            perf::Format::pick(md, json),
            all,
            &repo.unwrap_or_else(|| root.clone()),
        ),
        Cmd::PerfTrend {
            runs,
            from_secs,
            md,
            json,
        } => perf::trend(&runs, from_secs, perf::Format::pick(md, json)),
        Cmd::Posfetch610 { from, to } => posfetch::run(&from, &to),
        Cmd::InstallHooks => {
            let status = Command::new("git")
                .args(["config", "core.hooksPath", ".githooks"])
                .current_dir(&root)
                .status()
                .context("running git")?;
            anyhow::ensure!(
                status.success(),
                "git config failed (is this a git repository?)"
            );
            println!("hooks installed: commits now run `cargo xtask policy --staged`");
            Ok(())
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the workspace")
        .into()
}
