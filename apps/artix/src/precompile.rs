//! `artix precompile`: translates the game's shaders and makes the pipelines
//! earlier runs listed, outside the game and before play, into the caches
//! the game reads (`artix_gpu::pipeline::precompile`). Run it with the same
//! `ARTIX_*` switches as the game (the launcher does): the translation key
//! it prints must be the run's.

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::Result;
use artix_hle::modules::d3d12x::{precompile, shader_replace};

use crate::shader::{MAX_FILE, sources};

pub fn run(paths: Vec<PathBuf>, used_only: bool, if_needed: bool, jobs: Option<usize>) -> Result<()> {
    let cfg = artix_core::Config::load()?;
    artix_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?);
    // As the game does: the replaced programs' blobs are of our code.
    shader_replace::open().map_err(anyhow::Error::msg)?;
    let jobs = jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()));
    let done = precompile::pipelines(used_only, if_needed, jobs, || {
        if paths.is_empty() {
            return;
        }
        let containers = containers(&paths);
        eprintln!("precompile: {} shader containers in {} paths", containers.len(), paths.len());
        let ok = precompile::translate(&containers, jobs);
        eprintln!("precompile: {ok} of them translate");
    })
    .map_err(anyhow::Error::msg)?;
    if done.up_to_date {
        println!("precompile: up to date (nothing changed since the last precompile)");
    } else {
        println!(
            "precompile: {} pipelines in {:.0} s ({:.0}/s): {} compiled, {} already cached",
            done.pipelines,
            done.seconds,
            done.pipelines as f64 / done.seconds.max(0.001),
            done.compiled,
            done.cached
        );
    }
    Ok(())
}

/// Every shader container in the files under `paths` (as `artix translate`
/// finds them), each once.
fn containers(paths: &[PathBuf]) -> Vec<Vec<u8>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in paths {
        for entry in walkdir::WalkDir::new(root).into_iter().filter_map(Result::ok) {
            if !entry.file_type().is_file() || entry.metadata().map_or(0, |m| m.len()) > MAX_FILE {
                continue;
            }
            let Ok(data) = std::fs::read(entry.path()) else { continue };
            for source in sources(&data) {
                if let Some(bytes) = source.bytes()
                    && seen.insert(*blake3::hash(&bytes).as_bytes())
                {
                    out.push(bytes.into_owned());
                }
            }
        }
    }
    out
}
