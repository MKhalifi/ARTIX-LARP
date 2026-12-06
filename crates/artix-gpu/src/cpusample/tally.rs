//! The samples counted by place, and what is made of them: the file and the log's summary.

use std::collections::HashMap;
use std::fmt::Write as _;

use super::modules::{Kind, Module};

/// No module (generated code, or a library unloaded since).
pub(super) const NOWHERE: u16 = u16::MAX;
/// Functions of ours kept above the innermost frame.
pub(super) const CALLERS: usize = 4;

/// How a walk ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum End {
    /// At the title's code.
    Title,
    /// Enough functions of ours.
    #[default]
    Enough,
    /// Nowhere: the thread's start, a stack deeper than the copy, code without a module.
    Lost,
}

impl End {
    fn letter(self) -> char {
        match self {
            End::Title => 't',
            End::Enough => 'm',
            End::Lost => 'x',
        }
    }
}

/// Where a sample was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Stack {
    /// The executing instruction's module and the offset in it: exact in this executable, the
    /// function's start in the libraries with names, the exact offset in the title's and closed
    /// modules (no byte of them is read for it), 0 in every other.
    pub module: u16,
    pub rva: u32,
    /// Outside this executable: the module our innermost function called.
    pub called: u16,
    /// Functions of ours above, innermost first (0: none): the first is the exact place of the
    /// call when the sample is outside this executable, the others are their functions' starts.
    pub callers: [u32; CALLERS],
    pub end: End,
}

/// A thread, as the file has it.
#[derive(Clone, Debug, Default)]
pub(super) struct ThreadLine {
    pub id: u32,
    pub name: String,
    pub group: String,
    /// Processor time over the window.
    pub ms: f64,
    pub samples: u32,
}

/// Everything a window gave.
#[derive(Default)]
pub(super) struct Tally {
    pub counts: HashMap<(u16, Stack), u32>,
    pub threads: Vec<ThreadLine>,
    /// Seconds since the process started when the window began, and its length.
    pub from: f64,
    pub seconds: f64,
    pub frames: u64,
    pub hz: f64,
    pub rounds: u64,
    /// Processor time of the sampling thread itself (in no group).
    pub own_ms: f64,
    pub exe: String,
    pub symbols: String,
}

/// The kinds of place of the log's summary.
pub(super) const PLACES: [&str; 7] = [
    "artix.exe",
    "the title",
    "ntdll/kernel32",
    "d3d12/dxgi",
    "NVIDIA driver",
    "other",
    "no module",
];

/// A module's place in [`PLACES`].
pub(super) fn place(module: Option<(&str, Kind)>) -> usize {
    let Some((name, kind)) = module else { return 6 };
    let name = name.to_ascii_lowercase();
    match kind {
        Kind::Ours => 0,
        Kind::Title => 1,
        Kind::Named => 2,
        _ if name.starts_with("d3d12")
            || name.starts_with("dxgi")
            || name.starts_with("dstorage") =>
        {
            3
        }
        _ if name.starts_with("nv") => 4,
        _ => 5,
    }
}

impl Tally {
    /// Milliseconds one sample of a thread stands for.
    fn weight(&self, thread: u16) -> f64 {
        self.threads
            .get(usize::from(thread))
            .map_or(0.0, |t| t.ms / f64::from(t.samples.max(1)))
    }

    /// The summary's lines: the frame's CPU by group, each split by [`PLACES`]; of what is outside
    /// this executable, how much functions of ours called.
    pub(super) fn summary(&self, modules: &[Module]) -> Vec<String> {
        #[derive(Default)]
        struct Row {
            ms: f64,
            threads: usize,
            places: [f64; 7],
            called: f64,
        }
        let mut rows: HashMap<&str, Row> = HashMap::new();
        for t in self.threads.iter().filter(|t| t.ms > 0.0) {
            let row = rows.entry(&t.group).or_default();
            (row.ms, row.threads) = (row.ms + t.ms, row.threads + 1);
        }
        for ((thread, stack), n) in &self.counts {
            let Some(t) = self.threads.get(usize::from(*thread)) else {
                continue;
            };
            let ms = self.weight(*thread) * f64::from(*n);
            let at = place(
                modules
                    .get(usize::from(stack.module))
                    .map(|m| (m.name.as_str(), m.kind)),
            );
            let row = rows.entry(&t.group).or_default();
            row.places[at] += ms;
            if at != 0 && stack.callers[0] != 0 {
                row.called += ms;
            }
        }
        let frames = self.frames.max(1) as f64;
        let mut rows: Vec<_> = rows.into_iter().collect();
        rows.sort_by(|a, b| b.1.ms.total_cmp(&a.1.ms));
        rows.iter()
            .map(|(group, r)| {
                let split: Vec<String> = PLACES
                    .iter()
                    .zip(r.places)
                    .filter(|p| p.1 > 0.0)
                    .map(|(p, ms)| format!("{p} {:.1}", ms / frames))
                    .collect();
                format!(
                    "{group} ({} threads) {:.1}: {}; outside artix.exe but called by it {:.1}",
                    r.threads,
                    r.ms / frames,
                    split.join(", "),
                    r.called / frames
                )
            })
            .collect()
    }

    /// The file (`cargo xtask cpu-report` reads it; the fields are described in the module's doc).
    pub(super) fn text(&self, modules: &[Module]) -> String {
        let mut out = String::from("artix-cpu-sample 1\n");
        let _ = writeln!(out, "exe {}", self.exe);
        let _ = writeln!(out, "symbols {}", self.symbols);
        let _ = writeln!(
            out,
            "window from {:.1} seconds {:.3} frames {} hz {} rounds {} own_ms {:.1}",
            self.from, self.seconds, self.frames, self.hz, self.rounds, self.own_ms
        );
        let used: std::collections::HashSet<u16> = self
            .counts
            .keys()
            .flat_map(|(_, s)| [s.module, s.called])
            .collect();
        for (i, m) in modules
            .iter()
            .enumerate()
            .filter(|(i, _)| used.contains(&(*i as u16)))
        {
            // (Of the title's images not where they lay: only offsets in them are recorded.)
            let (base, size) = if m.kind == Kind::Title {
                (0, 0)
            } else {
                (m.base, m.size)
            };
            let name = m.name.as_str();
            let _ = writeln!(
                out,
                "module {i} {} {base:x} {size:x} {:x} {name}",
                m.kind.letter(),
                m.stamp
            );
        }
        for (i, t) in self
            .threads
            .iter()
            .enumerate()
            .filter(|(_, t)| t.ms > 0.0 || t.samples > 0)
        {
            let name = t.name.replace(['\n', '\r'], " ");
            let _ = writeln!(
                out,
                "thread {i} {} {:.3} {} {}|{name}",
                t.id, t.ms, t.samples, t.group
            );
        }
        let mut lines: Vec<_> = self.counts.iter().collect();
        lines.sort_by_key(|((t, s), n)| (*t, std::cmp::Reverse(**n), s.module, s.rva, s.callers));
        let module = |m: u16| {
            if m == NOWHERE {
                "-".to_owned()
            } else {
                m.to_string()
            }
        };
        for ((thread, s), n) in lines {
            let (at, called, end) = (module(s.module), module(s.called), s.end.letter());
            let _ = write!(out, "s {thread} {n} {at} {:x} {called} {end}", s.rva);
            for c in s.callers.iter().take_while(|c| **c != 0) {
                let _ = write!(out, " {c:x}");
            }
            out.push('\n');
        }
        out
    }
}
