//! The processors this process may run on, and how many threads each of
//! the layer's pools gets from them (`ARTIX_THREADS_AUTO`).
//!
//! `std::thread::available_parallelism` counts every processor of the PC on
//! Windows, also where the process was started on fewer (a launcher's or a
//! job's affinity, `start /affinity`): pools sized by it put more threads
//! than processors on that share of the PC. [`usable`] counts the process's
//! own processors; [`Topology::detect`] reads its cores (SMT, a hybrid's P-
//! and E-cores) within them.
//!
//! The rule (DILIH's `cpu_budget`, for the pools artix has), in cores of the
//! fastest kind (`fast`) and logical processors (`logical`):
//! - kept aside: one fast core for the thread that submits, and
//!   `clamp(fast / 2, 2, 4)` for the title's busiest threads; what is left
//!   is `spare = max(fast - 1 - title, 1)`;
//! - the wide jobs, which a submission waits for: `clamp(spare + 1, 2, 6)`
//!   (4 on 8 cores, as a quarter of 16 processors gave);
//! - the title's recording threads (`artix` subrender): 8 from 16 logical
//!   processors on, 6 from 12, else the title's own 5 (DILIH's list
//!   threads, 8 / 6 / 4; the title cannot have fewer than it was built
//!   with);
//! - DirectStorage's workers: half the logical processors, 2 to 8 (one per
//!   processor before: 16 on an 8-core, 16-thread PC);
//! - pipeline workers: three quarters of the logical processors, 2 to 24,
//!   as before (one-off work at the menu, below normal priority).
//!
//! `ARTIX_THREADS_AUTO=0` gives each pool its size from before (by
//! [`usable`]); a pool's own switch (`ARTIX_SUBRENDER_WORKERS`) wins either
//! way.

use std::sync::OnceLock;

/// The logical processors in the process's affinity mask, at least 1; the
/// PC's count where the system does not say. Asked once.
pub fn usable() -> usize {
    process_mask().1
}

/// The process's affinity mask (0: not told) and its processor count.
fn process_mask() -> (usize, usize) {
    static MASK: OnceLock<(usize, usize)> = OnceLock::new();
    *MASK.get_or_init(|| {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
        let all = std::thread::available_parallelism().map_or(4, |n| n.get());
        let (mut process, mut system) = (0usize, 0usize);
        // SAFETY: out pointers to locals; the pseudo handle needs no closing.
        let told = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } != 0;
        let usable = in_mask(told.then_some(process), all);
        if usable < all {
            tracing::info!("processors: the process was started on {usable} of the PC's {all}; the layer's pools are sized by those");
        }
        (if told { process } else { 0 }, usable)
    })
}

/// The processors of `mask` (none: `all`), never more than `all` (a mask
/// names one processor group) and at least 1.
fn in_mask(mask: Option<usize>, all: usize) -> usize {
    match mask {
        Some(mask) if mask != 0 => (mask.count_ones() as usize).min(all).max(1),
        _ => all.max(1),
    }
}

/// The processor as far as thread counts go: the process's share of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Topology {
    /// Cores of the fastest efficiency class (every core unless hybrid).
    pub fast_cores: usize,
    /// Cores of slower classes (a hybrid processor's E-cores).
    pub slow_cores: usize,
    /// Logical processors, all kinds.
    pub logical: usize,
    /// Whether the fast cores run two threads each.
    pub smt: bool,
}

impl Topology {
    /// `fast` cores (two threads each with `smt`) and `slow` ones of one.
    pub fn of(fast: usize, slow: usize, smt: bool) -> Topology {
        let fast = fast.max(1);
        Topology {
            fast_cores: fast,
            slow_cores: slow,
            logical: fast * (1 + usize::from(smt)) + slow,
            smt,
        }
    }

    /// From the cores' records (efficiency class, processors) within
    /// `allowed` (0: all); `None` without any.
    fn from_cores(cores: &[(u8, u64)], allowed: u64) -> Option<Topology> {
        let mine: Vec<(u8, u32)> = cores
            .iter()
            .map(|&(class, mask)| {
                (
                    class,
                    (if allowed == 0 { mask } else { mask & allowed }).count_ones(),
                )
            })
            .filter(|&(_, n)| n > 0)
            .collect();
        let best = mine.iter().map(|c| c.0).max()?;
        let fast: Vec<_> = mine.iter().filter(|c| c.0 == best).collect();
        Some(Topology {
            fast_cores: fast.len(),
            slow_cores: mine.len() - fast.len(),
            logical: mine.iter().map(|c| c.1 as usize).sum(),
            smt: fast.iter().any(|c| c.1 > 1),
        })
    }

    /// The process's share of this PC, asked of the system; without an
    /// answer, [`usable`] processors taken as two to a core.
    pub fn detect() -> Topology {
        let mask = process_mask().0 as u64;
        match system_cores().and_then(|cores| Topology::from_cores(&cores, mask)) {
            Some(t) => t,
            None => {
                let logical = usable();
                Topology {
                    fast_cores: (logical / 2).max(1),
                    slow_cores: 0,
                    logical,
                    smt: logical > 1,
                }
            }
        }
    }

    /// "8 cores / 16 threads (all alike, SMT)", "14 cores / 20 threads (6P + 8E, SMT)".
    pub fn describe(&self) -> String {
        let kinds = if self.slow_cores > 0 {
            format!("{}P + {}E", self.fast_cores, self.slow_cores)
        } else {
            "all alike".to_owned()
        };
        format!(
            "{} cores / {} threads ({kinds}{})",
            self.fast_cores + self.slow_cores,
            self.logical,
            if self.smt { ", SMT" } else { "" }
        )
    }
}

/// The process's [`Topology`], asked once.
pub fn this_pc() -> &'static Topology {
    static PC: OnceLock<Topology> = OnceLock::new();
    PC.get_or_init(Topology::detect)
}

/// One of the pools the rule sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pool {
    /// `artix-pipelines-N`: host pipelines made.
    Pipelines,
    /// `artix-wide-N`: a submission's refreshes spread out.
    Wide,
    /// `dstorage N`: streamed data read and unpacked.
    Storage,
    /// The title's recording threads (`artix` subrender).
    Recording,
}

impl Pool {
    pub const ALL: [Pool; 4] = [Pool::Pipelines, Pool::Wide, Pool::Storage, Pool::Recording];

    fn name(self) -> &'static str {
        match self {
            Pool::Pipelines => "pipelines",
            Pool::Wide => "wide",
            Pool::Storage => "storage",
            Pool::Recording => "recording",
        }
    }
}

/// What the rule gives a PC (the module's text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub pc: Topology,
    /// Fast cores kept for the title's busiest threads.
    pub title_cores: usize,
    /// Fast cores left beside them and the submitting thread.
    pub spare: usize,
}

impl Budget {
    pub fn of(pc: &Topology) -> Budget {
        let fast = pc.fast_cores.max(1);
        let title_cores = (fast / 2).clamp(2, 4);
        Budget {
            pc: *pc,
            title_cores,
            spare: fast.saturating_sub(1 + title_cores).max(1),
        }
    }

    /// The pool's threads by the rule.
    pub fn threads(&self, pool: Pool) -> usize {
        let logical = self.pc.logical.max(1);
        match pool {
            Pool::Pipelines => (logical * 3 / 4).clamp(2, 24),
            Pool::Wide => (self.spare + 1).clamp(2, 6),
            Pool::Storage => (logical / 2).clamp(2, 8),
            Pool::Recording => match logical {
                0..=11 => 5,
                12..=15 => 6,
                _ => 8,
            },
        }
    }
}

/// The pool's size before the rule, from `usable` processors.
fn before(pool: Pool, usable: usize) -> usize {
    match pool {
        Pool::Pipelines => (usable * 3 / 4).clamp(2, 24),
        Pool::Wide => (usable / 4).clamp(2, 6),
        Pool::Storage => usable.max(1),
        Pool::Recording => 8,
    }
}

/// Whether the pools are sized by the rule: unless `ARTIX_THREADS_AUTO=0`.
pub fn auto() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARTIX_THREADS_AUTO").map_or(true, |v| v.trim() != "0"))
}

/// The pool's size: by the rule, or with `ARTIX_THREADS_AUTO=0` its size
/// from before. The first call logs every pool's.
pub fn threads(pool: Pool) -> usize {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| tracing::info!("threads: {}", line()));
    if auto() {
        Budget::of(this_pc()).threads(pool)
    } else {
        before(pool, usable())
    }
}

/// "this process: 8 cores / 16 threads (all alike, SMT); kept 1 core to
/// submit, 4 for the title; pools by the PC: pipelines 12, wide 4, ...".
fn line() -> String {
    let budget = Budget::of(this_pc());
    let pools = Pool::ALL
        .iter()
        .map(|&p| {
            let (rule, old) = (budget.threads(p), before(p, usable()));
            if auto() || rule == old {
                format!("{} {rule}", p.name())
            } else {
                format!("{} {old} (the rule: {rule})", p.name())
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "this process: {}; kept 1 core to submit, {} for the title; pools {}: {pools}",
        budget.pc.describe(),
        budget.title_cores,
        if auto() {
            "by the PC"
        } else {
            "as before (ARTIX_THREADS_AUTO=0)"
        }
    )
}

/// Each core's efficiency class and processors (group 0), from
/// `GetLogicalProcessorInformationEx`; `None` where the system does not say
/// or has more than one processor group.
fn system_cores() -> Option<Vec<(u8, u64)>> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore,
    };
    let mut len = 0u32;
    // SAFETY: a null buffer asks for the size.
    unsafe {
        GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len)
    };
    // (In 8-byte words: the records hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer holds `len` bytes.
    if len == 0
        || unsafe {
            GetLogicalProcessorInformationEx(
                RelationProcessorCore,
                words.as_mut_ptr().cast(),
                &mut len,
            )
        } == 0
    {
        return None;
    }
    let bytes: Vec<u8> = words
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .take(len as usize)
        .collect();
    parse_cores(&bytes)
}

/// `RelationProcessorCore` records: `{ Relationship: u32, Size: u32,
/// Flags: u8, EfficiencyClass: u8, Reserved: [u8; 20], GroupCount: u16,
/// GroupMask: [GROUP_AFFINITY] }`, a `GROUP_AFFINITY` being its mask (8
/// bytes) and group (2) from offset 32. `None` on a cut record, a core in
/// another group, or none.
fn parse_cores(buf: &[u8]) -> Option<Vec<(u8, u64)>> {
    let word = |at: usize, n: usize| {
        buf[at..at + n]
            .iter()
            .rev()
            .fold(0u64, |v, &b| v << 8 | u64::from(b))
    };
    let mut cores = Vec::new();
    let mut at = 0;
    while at + 8 <= buf.len() {
        let size = word(at + 4, 4) as usize;
        if size < 48 || at + size > buf.len() {
            return None;
        }
        if word(at, 4) == 0 {
            if word(at + 30, 2) != 1 || word(at + 40, 2) != 0 {
                return None;
            }
            cores.push((buf[at + 9], word(at + 32, 8)));
        }
        at += size;
    }
    (!cores.is_empty()).then_some(cores)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_the_mask() {
        assert_eq!(in_mask(Some(0xffff), 16), 16);
        assert_eq!(in_mask(Some(0x3f), 16), 6);
        assert_eq!(in_mask(Some(0x555), 16), 6);
        assert_eq!(in_mask(None, 12), 12);
        assert_eq!(in_mask(Some(0), 12), 12);
        // a 64-processor group's mask on a PC that counts fewer
        assert_eq!(in_mask(Some(usize::MAX), 32), 32);
        assert_eq!(in_mask(None, 0), 1);
    }

    fn sizes(pc: Topology) -> [usize; 4] {
        let b = Budget::of(&pc);
        Pool::ALL.map(|p| b.threads(p))
    }

    /// What the rule picks on testers' PCs: pipelines, wide, storage, recording.
    #[test]
    fn the_rule_on_testers_pcs() {
        let cases = [
            (Topology::of(4, 0, true), [6, 2, 4, 5]),
            (Topology::of(6, 0, false), [4, 3, 3, 5]),
            (Topology::of(6, 0, true), [9, 3, 6, 6]),
            (Topology::of(8, 0, true), [12, 4, 8, 8]),
            (Topology::of(16, 0, true), [24, 6, 8, 8]),
            (Topology::of(6, 8, true), [15, 3, 8, 8]),
            (Topology::of(3, 0, true), [4, 2, 3, 5]),
        ];
        for (pc, want) in cases {
            assert_eq!(sizes(pc), want, "{}", pc.describe());
        }
    }

    /// The PC the sizes were tuned on (8 cores, 16 threads) keeps them, but
    /// for storage (16 there before).
    #[test]
    fn the_tuned_pc_keeps_its_sizes() {
        let pc = Topology::of(8, 0, true);
        for pool in [Pool::Pipelines, Pool::Wide, Pool::Recording] {
            assert_eq!(Budget::of(&pc).threads(pool), before(pool, 16), "{pool:?}");
        }
        assert_eq!(Budget::of(&pc).threads(Pool::Storage), 8);
    }

    #[test]
    fn more_cores_never_give_fewer_threads() {
        for fast in 1..40 {
            for smt in [false, true] {
                let (a, b) = (
                    Budget::of(&Topology::of(fast, 0, smt)),
                    Budget::of(&Topology::of(fast + 1, 0, smt)),
                );
                for pool in Pool::ALL {
                    assert!(
                        a.threads(pool) >= 1 && a.threads(pool) <= b.threads(pool),
                        "{pool:?} at {fast}"
                    );
                }
            }
        }
    }

    /// A buffer as the system writes it: one record per core.
    fn record(class: u8, smt: bool, mask: u64) -> Vec<u8> {
        let mut r = vec![0u8; 48];
        r[4..8].copy_from_slice(&48u32.to_le_bytes());
        r[8] = u8::from(smt);
        r[9] = class;
        r[30..32].copy_from_slice(&1u16.to_le_bytes());
        r[32..40].copy_from_slice(&mask.to_le_bytes());
        r
    }

    #[test]
    fn records_are_read_into_a_topology() {
        // 2 P-cores with two threads, 3 E-cores with one.
        let mut buf = Vec::new();
        buf.extend(record(1, true, 0b11));
        buf.extend(record(1, true, 0b1100));
        for i in 0..3 {
            buf.extend(record(0, false, 1 << (4 + i)));
        }
        let cores = parse_cores(&buf).unwrap();
        let t = Topology::from_cores(&cores, 0).unwrap();
        assert_eq!(
            t,
            Topology {
                fast_cores: 2,
                slow_cores: 3,
                logical: 7,
                smt: true
            }
        );
        assert_eq!(t.describe(), "5 cores / 7 threads (2P + 3E, SMT)");
        // A process on one thread of each P-core and one E-core.
        assert_eq!(
            Topology::from_cores(&cores, 0b1_0101).unwrap(),
            Topology {
                fast_cores: 2,
                slow_cores: 1,
                logical: 3,
                smt: false
            }
        );
        // Only on E-cores: they are its fastest.
        assert_eq!(
            Topology::from_cores(&cores, 0b11_0000).unwrap(),
            Topology::of(2, 0, false)
        );
        // A cut record, or none.
        assert!(parse_cores(&buf[..40]).is_none());
        assert!(parse_cores(&[]).is_none());
        assert_eq!(Topology::from_cores(&[], 0), None);
    }

    /// An 8-core SMT PC with the process on 6 cores' first threads (the
    /// simulation's `0x555`) or on 3 whole cores (`0x3f`).
    #[test]
    fn a_process_on_part_of_the_pc() {
        let pc: Vec<(u8, u64)> = (0..8).map(|i| (0, 0b11 << (2 * i))).collect();
        assert_eq!(
            Topology::from_cores(&pc, 0x555).unwrap(),
            Topology::of(6, 0, false)
        );
        assert_eq!(
            Topology::from_cores(&pc, 0x3f).unwrap(),
            Topology::of(3, 0, true)
        );
        assert_eq!(
            Topology::from_cores(&pc, 0).unwrap(),
            Topology::of(8, 0, true)
        );
    }

    #[test]
    fn this_process() {
        let n = usable();
        assert!(
            n >= 1 && n <= std::thread::available_parallelism().map_or(usize::MAX, |n| n.get())
        );
        let pc = Topology::detect();
        assert!(
            pc.fast_cores >= 1 && pc.logical >= pc.fast_cores + pc.slow_cores && pc.logical <= n
        );
        println!("{}", line());
    }
}
