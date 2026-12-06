//! (`ARTIX_DSTORAGE_SAME=1`, off unless set; read once) A compressed request
//! from a file read before (the same file, offset, sizes and decoding) into
//! the same destination, whose bytes there still hash (BLAKE3) to what the
//! read before left, is not read nor inflated nor unpacked: the destination
//! holds what it would get. What a write tells is still told (a title
//! address's guards opened and the write noted, as [`super::into_destination`]
//! does), so the GPU side's copies are taken again as after a real write.
//!
//! Ported from DropItLikeItsHot's `DILIH_DSTORAGE_SAME` (36749795e), itself
//! from readmet3xt-lab/foxhound's `ARTIX_DSTORAGE_SAME` (0433dc9, ad49c2d,
//! d406463; GPL-3.0). There 77-96 % of the requests while the camera turned
//! were such repeats (AO232/AO236/AO237), but with it on (AO256) the one
//! lock every request takes and the hashing of the destination after every
//! write cost more than they saved: off by default, an experiment.
//!
//! A piece's first read only notes its destination; from its second on, the
//! destination's hash after the write. Only destinations at an address of
//! the title or of a transient buffer; others always run. At most 2^18
//! pieces (then those without a hash go, then all). Line every 10 s while
//! on (`artix_hle::modules::dstorage::same`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use artix_gpu::mips::Destination;

use super::Request;
use super::store::{FileId, Key};

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARTIX_DSTORAGE_SAME").is_ok_and(|v| v.trim() == "1"))
}

/// A request's key, while on and its source is a file the store can tell
/// apart.
pub(super) fn key(request: &Request, file: Option<&FileId>) -> Option<Key> {
    file.filter(|_| on()).map(|f| Key::of(f, request))
}

#[derive(Clone, Copy)]
struct Left {
    at: usize,
    hash: Option<[u8; 32]>,
}

static LEFT: Mutex<Option<HashMap<Key, Left>>> = Mutex::new(None);
/// Done at once, their bytes, run as the destination differs, as its bytes
/// differ, hashing ns.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const MOST: usize = 1 << 18;

fn hash(at: usize, len: usize) -> [u8; 32] {
    let started = std::time::Instant::now();
    // SAFETY: the request's destination of `len` bytes, its until completion.
    let hash =
        *blake3::hash(unsafe { std::slice::from_raw_parts(at as *const u8, len) }).as_bytes();
    COUNTS[4].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    hash
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Done: the destination holds it.
    Holds,
    /// Not seen, or seen once: run.
    New,
    /// Run: another destination (2) or bytes that differ (3).
    Differs(usize),
}

fn judge(left: Option<Left>, at: usize, now: impl FnOnce() -> [u8; 32]) -> Verdict {
    match left {
        None | Some(Left { hash: None, .. }) => Verdict::New,
        Some(l) if l.at != at => Verdict::Differs(2),
        Some(Left {
            hash: Some(want), ..
        }) => {
            if now() == want {
                Verdict::Holds
            } else {
                Verdict::Differs(3)
            }
        }
    }
}

/// The destination's address and length, if it is memory to look at.
fn place(request: &Request, into: Option<&Destination>) -> Option<(usize, usize)> {
    matches!(into, Some(Destination::Title | Destination::Buffer(_))).then_some((
        request.destination as usize,
        request.destination_size as usize,
    ))
}

/// Whether `request` (of key `key`) is done already: its destination holds
/// what it would get. Then what a write tells is told.
pub(super) fn holds(request: &Request, into: Option<&Destination>, key: &Key) -> bool {
    let Some((at, len)) = place(request, into) else {
        return false;
    };
    if !holds_at(key, at, len) {
        return false;
    }
    // A transient buffer is our own memory, with nothing to tell.
    if matches!(into, Some(Destination::Title)) {
        artix_gpu::kernel_write_begins(at, len);
        artix_gpu::kernel_wrote(at, len);
    }
    true
}

fn holds_at(key: &Key, at: usize, len: usize) -> bool {
    let left = LEFT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(key).copied());
    let verdict = judge(left, at, || hash(at, len));
    line();
    match verdict {
        Verdict::Holds => {
            COUNTS[0].fetch_add(1, Relaxed);
            COUNTS[1].fetch_add(len as u64, Relaxed);
            true
        }
        Verdict::New => false,
        Verdict::Differs(i) => {
            COUNTS[i].fetch_add(1, Relaxed);
            false
        }
    }
}

/// `request` (key `key`) has written its destination: noted; hashed from
/// the piece's second read on.
pub(super) fn wrote(request: &Request, into: Option<&Destination>, key: Key) {
    if let Some((at, len)) = place(request, into) {
        wrote_at(key, at, len);
    }
}

fn wrote_at(key: Key, at: usize, len: usize) {
    let seen = LEFT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|m| m.contains_key(&key));
    let hash = seen.then(|| hash(at, len));
    let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
    let map = left.get_or_insert_with(HashMap::new);
    if map.len() >= MOST && !map.contains_key(&key) {
        map.retain(|_, l| l.hash.is_some());
        if map.len() >= MOST {
            map.clear();
        }
    }
    map.insert(key, Left { at, hash });
}

fn line() {
    static SAID: AtomicU64 = AtomicU64::new(0);
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    let now = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
        + 1;
    let said = SAID.load(Relaxed);
    if now < said + 10_000 || SAID.compare_exchange(said, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let c = COUNTS.each_ref().map(|n| n.load(Relaxed));
    tracing::info!(
        "dstorage: repeats into a destination holding what they would get (ARTIX_DSTORAGE_SAME), since the start: \
         {} completed at once ({} MB not read nor decoded); run anyway: {} to another destination, {} whose bytes \
         differ; hashing {} ms in all",
        c[0],
        c[1] >> 20,
        c[2],
        c[3],
        c[4] / 1_000_000
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_hashed_repeat_into_the_same_bytes_is_done() {
        let h = [7u8; 32];
        let left = |at, hash| Some(Left { at, hash });
        assert_eq!(judge(None, 0x1000, || h), Verdict::New, "first read");
        assert_eq!(
            judge(left(0x1000, None), 0x1000, || h),
            Verdict::New,
            "second: run, then hashed"
        );
        assert_eq!(judge(left(0x1000, Some(h)), 0x1000, || h), Verdict::Holds);
        assert_eq!(
            judge(left(0x1000, Some(h)), 0x1000, || [8; 32]),
            Verdict::Differs(3)
        );
        assert_eq!(
            judge(left(0x1000, Some(h)), 0x2000, || h),
            Verdict::Differs(2)
        );
    }

    /// A destination left alone is held after two reads; a changed byte runs.
    #[test]
    fn a_destination_left_alone_is_held_after_two_reads() {
        let mut out = vec![5u8; 4096];
        let (at, len) = (out.as_ptr() as usize, out.len());
        let mut key = [0u8; 48];
        key[..8].copy_from_slice(&(at as u64).to_le_bytes());
        let key = Key::for_test(key);
        assert!(!holds_at(&key, at, len));
        wrote_at(key, at, len);
        assert!(!holds_at(&key, at, len), "seen once: not hashed yet");
        wrote_at(key, at, len);
        assert!(holds_at(&key, at, len));
        assert!(!holds_at(&key, at + 1, len - 1), "another destination");
        out[100] = 6;
        assert!(
            !holds_at(&key, out.as_ptr() as usize, len),
            "the bytes changed"
        );
    }
}
