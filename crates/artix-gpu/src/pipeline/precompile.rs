//! `artix precompile`: the title's pipelines made outside the game, before
//! play, as DILIH's `translate --cache --pipelines` did. Every pipeline of
//! the list earlier runs wrote (`super::created`) is translated and created
//! on every processor, its blob kept where the game loads it
//! (`super::blobs`, the host's own folder), the ones runs drew with
//! (`used-pipelines.txt`) first. What is cached already is passed over, so
//! a precompile cut short (Ctrl+C: entries are written whole or not at
//! all) goes on where it stopped. The game then holds at its menu only for
//! what is still missing (`super::make::listed`).
//!
//! The translations are those of the switches this process runs with: a
//! precompile with other `ARTIX_*` translator switches than the game's fills
//! a cache the game never reads (DILIH: AO180). The key it filled is said,
//! and kept in [`STAMP`] with the blob folder and the list's length, so
//! `--if-needed` returns at once when nothing changed.

use std::collections::HashSet;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use super::make::Pending;

/// Beside the list: what the last whole precompile was made for.
const STAMP: &str = "precompiled.txt";

/// How a precompile ended.
pub struct Done {
    /// Pipelines it went through; those compiled, and those passed over or
    /// loaded because their blob was there.
    pub pipelines: usize,
    pub compiled: u64,
    pub cached: u64,
    pub seconds: f64,
    /// Nothing to do (`--if-needed` and the stamp matched).
    pub up_to_date: bool,
}

/// The translator's key and the host's blob folder (made with the host
/// device, which both depend on); `None` without a host device or cache.
pub fn key() -> Option<(String, String)> {
    crate::host::host()?;
    let folder = super::blobs::folder()?;
    Some((crate::shader_cache::key_hex(), folder.file_name()?.to_string_lossy().into_owned()))
}

/// Translates the shader containers `containers` into the cache on `jobs`
/// threads, with a bar; how many translated.
pub fn translate(containers: &[Vec<u8>], jobs: usize) -> usize {
    let next = AtomicUsize::new(0);
    let ok = AtomicUsize::new(0);
    let finished = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| bar("shaders", containers.len(), || next.load(Relaxed).min(containers.len()), &finished, String::new));
        let workers: Vec<_> = (0..jobs)
            .map(|_| {
                s.spawn(|| {
                    while let Some(c) = containers.get(next.fetch_add(1, Relaxed)) {
                        if crate::shader_cache::translate_into_cache(c) {
                            ok.fetch_add(1, Relaxed);
                        }
                    }
                })
            })
            .collect();
        workers.into_iter().for_each(|w| drop(w.join()));
        finished.store(true, Relaxed);
    });
    ok.into_inner()
}

/// Makes the listed pipelines on `jobs` threads: the used ones first
/// (compute before graphics, the slowest), then the rest, or with
/// `used_only` the used ones and every compute pipeline (what the game's
/// start holds for). With `if_needed`, nothing when the stamp says this
/// translator, host folder and list were done already; `first` runs after
/// that check (the translation of the game's files).
pub fn pipelines(used_only: bool, if_needed: bool, jobs: usize, first: impl FnOnce()) -> Result<Done, String> {
    let began = Instant::now();
    let (key, folder) = key().ok_or("no host device or no cache folder")?;
    let dir = super::blobs::dir().ok_or("no cache folder")?;
    let list = super::created::list();
    let used = super::created::keys(super::created::USED);
    let stamp = format!(
        "translation {key}\nblobs {folder}\nlisted {}\nused {}\nmode {}\n",
        list.len(),
        used.len(),
        if used_only { "used" } else { "all" }
    );
    eprintln!("precompile: translation key {key}\nprecompile: blobs into {}", dir.join(&folder).display());
    if if_needed && std::fs::read_to_string(dir.join(STAMP)).is_ok_and(|s| s == stamp || s.replace("mode all", "mode used") == stamp) {
        return Ok(Done { pipelines: 0, compiled: 0, cached: 0, seconds: 0.0, up_to_date: true });
    }
    first();
    if list.is_empty() {
        eprintln!("precompile: no pipeline list yet (written by the first run of the game); only translations were made");
    }
    let order = ordered(&list, &used, used_only);
    let bytes = super::created::container_bytes();
    let mut stored = super::created::ListedShaders::new(&bytes);
    let with_variant = super::created::keys(super::created::QUAD);
    let mut todo: Vec<Arc<Pending>> = Vec::new();
    for &i in &order {
        let l = &list[i];
        let shaders: Option<Vec<_>> = l.shaders.iter().map(|(stage, hash)| stored.resolve(stage, hash)).collect();
        let Some(shaders) = shaders else { continue };
        let p = Arc::new(Pending::new(shaders, l.graphics()));
        // As the game's start does: the variants a draw of some run asked for.
        if p.graphics.is_some() && with_variant.contains(p.key()) {
            todo.push(Arc::new(Pending::quad_of(&p)));
        }
        todo.push(p);
    }
    drop(stored);
    drop(bytes);
    let [made0, loaded0, passed0] = counts();
    let next = AtomicUsize::new(0);
    let finished = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            bar("pipelines", todo.len(), || next.load(Relaxed).min(todo.len()), &finished, || {
                let [m, l, p] = counts();
                format!("  compiled {}, from cache {}", m - made0, l - loaded0 + p - passed0)
            })
        });
        let workers: Vec<_> = (0..jobs)
            .map(|_| {
                s.spawn(|| {
                    while let Some(p) = todo.get(next.fetch_add(1, Relaxed)) {
                        p.make();
                    }
                })
            })
            .collect();
        workers.into_iter().for_each(|w| drop(w.join()));
        finished.store(true, Relaxed);
    });
    super::blobs::flush();
    let [made, loaded, passed] = counts();
    if let Err(e) = std::fs::write(dir.join(STAMP), stamp) {
        eprintln!("precompile: {STAMP} not written: {e}");
    }
    Ok(Done {
        pipelines: todo.len(),
        compiled: made - made0,
        cached: loaded - loaded0 + passed - passed0,
        seconds: began.elapsed().as_secs_f64(),
        up_to_date: false,
    })
}

/// Compiled, loaded from a blob, and passed over for a blob on disk.
fn counts() -> [u64; 3] {
    use super::blobs::{LOADED, MADE, PASSED_OVER};
    [MADE.load(Relaxed), LOADED.load(Relaxed), PASSED_OVER.load(Relaxed)]
}

/// The order the list is made in: the used ones (compute first), then the
/// other compute pipelines, then the other graphics pipelines; with
/// `used_only` the used ones and every compute pipeline.
fn ordered(list: &[super::created::Listed], used: &HashSet<String>, used_only: bool) -> Vec<usize> {
    let rank = |i: usize| {
        let compute = list[i].shaders.iter().all(|(stage, _)| *stage == "compute");
        match (used.contains(&list[i].key()), compute) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (false, false) => 3,
        }
    };
    let mut order: Vec<(u8, usize)> = (0..list.len()).map(|i| (rank(i), i)).filter(|&(r, _)| !used_only || r < 3).collect();
    order.sort_by_key(|&(r, i)| (r, i));
    order.into_iter().map(|(_, i)| i).collect()
}

/// A bar on the console, every half second until `finished`: `what`,
/// done of `total`, the rate, the time left at that rate, and `extra`.
fn bar(what: &str, total: usize, done: impl Fn() -> usize, finished: &AtomicBool, extra: impl Fn() -> String) {
    let began = Instant::now();
    loop {
        let end = finished.load(Relaxed);
        let n = if end { total } else { done() };
        let secs = began.elapsed().as_secs_f64().max(0.001);
        let rate = n as f64 / secs;
        let left = if rate > 0.0 { (total - n) as f64 / rate } else { 0.0 };
        eprint!("\r{}", line(what, n, total, rate, left, &extra()));
        let _ = std::io::stderr().flush();
        if end {
            eprintln!();
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn line(what: &str, n: usize, total: usize, rate: f64, left: f64, extra: &str) -> String {
    const WIDTH: usize = 30;
    let filled = (n * WIDTH).checked_div(total).unwrap_or(WIDTH);
    let left = left as u64;
    format!(
        "{what:<9} [{}{}] {n}/{total}  {rate:.0}/s  ETA {}:{:02}:{:02}{extra}   ",
        "#".repeat(filled),
        ".".repeat(WIDTH - filled),
        left / 3600,
        left / 60 % 60,
        left % 60
    )
}

#[cfg(test)]
mod tests {
    use super::line;

    #[test]
    fn the_bar_reads() {
        assert_eq!(
            line("pipelines", 50, 200, 12.4, 3725.0, ", x"),
            "pipelines [#######.......................] 50/200  12/s  ETA 1:02:05, x   "
        );
        assert!(line("shaders", 0, 0, 0.0, 0.0, "").contains("[##############################] 0/0"));
    }
}
