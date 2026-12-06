//! `cargo xtask cpu-report`: the file of the sampling CPU profiler
//! (`ARTIX_CPU_SAMPLE`, `crates/artix-gpu/src/cpusample.rs`, whose doc has
//! the file's format) as functions, overall, by thread group and by artix
//! subsystem. The title's code is listed by image and offset alone: nothing
//! here opens its files or names its addresses.

mod symbols;

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// A module of the file: its kind is `o` this executable, `t` the title,
/// `n` a system library with names, `p` plain, `c` closed.
#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    pub kind: char,
    pub stamp: u32,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Thread {
    ms: f64,
    samples: u32,
    group: String,
    name: String,
}

#[derive(Debug, Clone, PartialEq)]
struct Sample {
    thread: usize,
    count: u32,
    module: Option<usize>,
    rva: u32,
    called: Option<usize>,
    end: char,
    callers: Vec<u32>,
}

#[derive(Debug, Default, Clone)]
struct Profile {
    exe: String,
    symbols: String,
    window: HashMap<String, f64>,
    modules: HashMap<usize, Module>,
    threads: BTreeMap<usize, Thread>,
    samples: Vec<Sample>,
}

fn parse(text: &str) -> Result<Profile> {
    let mut lines = text.lines();
    if lines.next() != Some("artix-cpu-sample 1") {
        bail!("not a CPU sample file (its first line should be \"artix-cpu-sample 1\")");
    }
    let mut p = Profile::default();
    for (i, line) in lines.enumerate() {
        record(&mut p, line).with_context(|| format!("line {}: {line:?}", i + 2))?;
    }
    Ok(p)
}

fn record(p: &mut Profile, line: &str) -> Result<()> {
    let (kind, rest) = line.split_once(' ').unwrap_or((line, ""));
    let hex = |s: &str| u32::from_str_radix(s, 16);
    let module =
        |s: &str| -> Result<Option<usize>> { Ok(if s == "-" { None } else { Some(s.parse()?) }) };
    match kind {
        "exe" => p.exe = rest.into(),
        "symbols" => p.symbols = rest.into(),
        "window" => {
            let words: Vec<&str> = rest.split(' ').collect();
            for pair in words.chunks_exact(2) {
                p.window.insert(pair[0].into(), pair[1].parse()?);
            }
        }
        "module" => {
            let f: Vec<&str> = rest.splitn(6, ' ').collect();
            anyhow::ensure!(f.len() == 6 && !f[1].is_empty(), "six fields expected");
            p.modules.insert(
                f[0].parse()?,
                Module {
                    kind: f[1].chars().next().unwrap_or('c'),
                    stamp: hex(f[4])?,
                    name: f[5].into(),
                },
            );
        }
        "thread" => {
            let f: Vec<&str> = rest.splitn(5, ' ').collect();
            anyhow::ensure!(f.len() == 5, "five fields expected");
            let (group, name) = f[4].split_once('|').unwrap_or((f[4], ""));
            p.threads.insert(
                f[0].parse()?,
                Thread {
                    ms: f[2].parse()?,
                    samples: f[3].parse()?,
                    group: group.into(),
                    name: name.into(),
                },
            );
        }
        "s" => {
            let f: Vec<&str> = rest.split(' ').collect();
            anyhow::ensure!(f.len() >= 6, "at least six fields expected");
            p.samples.push(Sample {
                thread: f[0].parse()?,
                count: f[1].parse()?,
                module: module(f[2])?,
                rva: hex(f[3])?,
                called: module(f[4])?,
                end: f[5].chars().next().unwrap_or('x'),
                callers: f[6..].iter().map(|c| hex(c)).collect::<Result<_, _>>()?,
            });
        }
        // (A later version's record.)
        _ => {}
    }
    Ok(())
}

/// What an address is called.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Named {
    pub function: String,
    /// The innermost function inlined there.
    pub inlined: Option<String>,
}

/// Gives names to a module's offsets.
pub trait Names {
    fn at(&mut self, module: &Module, rva: u32) -> Named;
}

/// Time in a function, and what it is made of.
#[derive(Default)]
struct Entry {
    ms: f64,
    parts: HashMap<String, f64>,
    callers: HashMap<String, f64>,
}

#[derive(Default)]
struct Group {
    ms: f64,
    threads: usize,
    samples: u64,
    /// Time of threads that were never caught running.
    unseen: f64,
    modules: HashMap<String, f64>,
    ours: f64,
    /// Outside the executable, called by a function of ours; by the title's
    /// code; neither found.
    by_ours: f64,
    by_title: f64,
    by_none: f64,
    title: f64,
    functions: HashMap<String, Entry>,
    called: HashMap<String, Entry>,
    system: HashMap<String, f64>,
    /// Time with a function of ours anywhere on the stack: its own and
    /// what it calls, in the executable or outside.
    within: HashMap<String, f64>,
    /// The title's code by `<image>+<offset>`.
    title_places: HashMap<String, f64>,
    /// By the artix subsystem ([`subsystem`]) of the innermost function of
    /// ours that is not a library's: its own time and what it calls.
    subsystems: HashMap<String, f64>,
}

/// The section of every thread together.
const ALL: &str = "all threads";

/// The artix crate and module a function is in (`artix_gpu::host`), else its
/// crate (`artix_gpu` for a type's method at the crate's root).
fn subsystem(name: &str) -> String {
    let path = &name[name.find("artix_").unwrap_or(0)..];
    let mut parts = path.trim_start_matches('<').split("::").map(|p| {
        p.split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("")
    });
    let krate = parts.next().unwrap_or("");
    match parts.next() {
        Some(m) if krate.starts_with("artix") && m.starts_with(|c: char| c.is_ascii_lowercase()) => {
            format!("{krate}::{m}")
        }
        _ => krate.into(),
    }
}

/// Whether a function is a library's built into the executable (its caller
/// says more).
fn library(name: &str) -> bool {
    let name = name.trim_start_matches('<');
    // (A library's function made for a closure of ours, `FnOnce::call_once<artix_gpu::...>`.)
    if name.contains("artix_") {
        return false;
    }
    [
        "alloc::",
        "core::",
        "std::",
        "hashbrown::",
        "__rust",
        "__rdl",
        "mem",
        "windows_",
    ]
    .iter()
    .any(|p| name.starts_with(p))
}

/// A function's name, cut where its generic arguments run on.
fn cut(name: &str) -> String {
    const LONGEST: usize = 160;
    match name.char_indices().nth(LONGEST) {
        Some((at, _)) => format!("{}...", &name[..at]),
        None => name.into(),
    }
}

fn short(module: &str) -> &str {
    module.strip_suffix(".dll").unwrap_or(module)
}

fn groups(p: &Profile, names: &mut dyn Names) -> Vec<(String, Group)> {
    let mut all: HashMap<&str, Group> = HashMap::new();
    for t in p.threads.values() {
        let g = all.entry(&t.group).or_default();
        g.ms += t.ms;
        g.threads += 1;
        g.samples += u64::from(t.samples);
        if t.samples == 0 {
            g.unseen += t.ms;
        }
    }
    let exe = p.modules.values().find(|m| m.kind == 'o');
    let mut known: HashMap<(Option<usize>, u32), Named> = HashMap::new();
    for s in &p.samples {
        let Some(t) = p.threads.get(&s.thread) else {
            continue;
        };
        let ms = t.ms / f64::from(t.samples.max(1)) * f64::from(s.count);
        let g = all.entry(&t.group).or_default();
        let module = s.module.and_then(|m| p.modules.get(&m));
        let place = module.map_or("(no module)", |m| m.name.as_str());
        *g.modules.entry(place.into()).or_default() += ms;
        if module.is_some_and(|m| m.kind == 't') {
            g.title += ms;
            let at = format!("{}+{:#x}", short(place), s.rva);
            *g.title_places.entry(at).or_default() += ms;
            *g.subsystems.entry("(the title's code)".into()).or_default() += ms;
            continue;
        }
        let mut name = |key: Option<usize>, module: Option<&Module>, rva: u32| {
            let make = || module.map_or_else(Named::default, |m| names.at(m, rva));
            known.entry((key, rva)).or_insert_with(make).clone()
        };
        let callers: Vec<Named> = s.callers.iter().map(|c| name(None, exe, *c)).collect();
        // The first function that is not a library's, if one was kept.
        let telling = callers
            .iter()
            .find(|c| !library(&c.function))
            .or(callers.first());
        // Each function of the stack once (a function that calls itself counts once).
        let mut stack: Vec<&str> = callers.iter().map(|c| c.function.as_str()).collect();
        let leaf = module
            .is_some_and(|m| m.kind == 'o')
            .then(|| name(s.module, module, s.rva));
        if let Some(leaf) = &leaf {
            stack.push(&leaf.function);
        }
        let owner = leaf.iter().chain(&callers).find(|c| !library(&c.function));
        let owner = match owner {
            Some(c) => subsystem(&c.function),
            None if s.end == 't' => "(called by the title's code)".into(),
            None => "(no function of ours)".into(),
        };
        *g.subsystems.entry(owner).or_default() += ms;
        stack.sort_unstable();
        stack.dedup();
        for f in stack.into_iter().filter(|f| !f.is_empty()) {
            *g.within.entry(f.into()).or_default() += ms;
        }
        if let Some(here) = leaf {
            g.ours += ms;
            let e = g.functions.entry(here.function).or_default();
            e.ms += ms;
            if let Some(inlined) = here.inlined {
                *e.parts.entry(inlined).or_default() += ms;
            }
            if let Some(c) = telling {
                *e.callers.entry(c.function.clone()).or_default() += ms;
            }
            continue;
        }
        let what = match module {
            Some(m) if m.kind == 'n' => name(s.module, module, s.rva).function,
            _ => place.to_string(),
        };
        if module.is_some_and(|m| m.kind == 'n') {
            *g.system.entry(what.clone()).or_default() += ms;
        }
        match telling {
            Some(c) => {
                g.by_ours += ms;
                let e = g.called.entry(c.function.clone()).or_default();
                e.ms += ms;
                let through = s
                    .called
                    .filter(|c| s.module != Some(*c))
                    .and_then(|c| p.modules.get(&c));
                let part = through
                    .map_or_else(|| what.clone(), |m| format!("{} > {what}", short(&m.name)));
                *e.parts.entry(part).or_default() += ms;
            }
            None if s.end == 't' => g.by_title += ms,
            None => g.by_none += ms,
        }
    }
    let mut all: Vec<_> = all.into_iter().map(|(k, g)| (k.to_string(), g)).collect();
    all.sort_by(|a, b| b.1.ms.total_cmp(&a.1.ms));
    all
}

fn sorted<'a>(m: &'a HashMap<String, f64>) -> Vec<(&'a str, f64)> {
    let mut v: Vec<(&'a str, f64)> = m.iter().map(|(k, v)| (k.as_str(), *v)).collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    v
}

fn entries(m: &HashMap<String, Entry>) -> Vec<(&String, &Entry)> {
    let mut v: Vec<_> = m.iter().collect();
    v.sort_by(|a, b| b.1.ms.total_cmp(&a.1.ms).then(a.0.cmp(b.0)));
    v
}

/// The largest few of a function's parts, as shares of it.
fn parts(m: &HashMap<String, f64>, of: f64, n: usize) -> String {
    sorted(m)
        .iter()
        .filter(|p| p.1 >= of * 0.05)
        .take(n)
        .map(|(k, v)| format!("{} {:.0} %", cut(k), 100.0 * v / of.max(1e-9)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn render(p: &Profile, names: &mut dyn Names, top: usize, notes: &[String]) -> String {
    let get = |k: &str| p.window.get(k).copied().unwrap_or(0.0);
    let (frames, seconds) = (get("frames"), get("seconds"));
    let (per, unit) = if frames > 0.0 {
        (frames, "ms a frame")
    } else {
        (seconds.max(1e-3), "ms a second")
    };
    let groups = groups(p, names);
    let total: f64 = groups.iter().map(|g| g.1.ms).sum();
    let samples: u64 = groups.iter().map(|g| g.1.samples).sum();
    let mut o = String::new();
    let _ = writeln!(o, "# CPU sample");
    let _ = writeln!(
        o,
        "\n- {seconds:.1} s from second {:.0} on, {frames:.0} frames{}; {samples} samples in {:.0} looks (asked: {:.0} a second)",
        get("from"),
        if frames > 0.0 {
            format!(" ({:.1} ms each)", seconds * 1e3 / frames)
        } else {
            String::new()
        },
        get("rounds"),
        get("hz"),
    );
    let _ = writeln!(
        o,
        "- All threads together {:.1} {unit}; the sampler itself took {:.1} more",
        total / per,
        get("own_ms") / per
    );
    let _ = writeln!(
        o,
        "- One sample is about {:.3} {unit}: a line of n samples is good to about its square root",
        total / per / samples.max(1) as f64
    );
    let _ = writeln!(o, "- `{}`", p.exe);
    for n in notes {
        let _ = writeln!(o, "- **{n}**");
    }
    let _ = writeln!(
        o,
        "\n## Thread groups ({unit})\n\n| group | threads | samples | all | our code | called by our code | the title's code | called by the title's | caller not known |\n|---|---|---|---|---|---|---|---|---|"
    );
    let row = |o: &mut String, name: &str, g: [f64; 6], threads: usize, samples: u64| {
        let g = g.map(|v| format!("{:.1}", v / per)).join(" | ");
        let _ = writeln!(o, "| {name} | {threads} | {samples} | {g} |");
    };
    let mut sum = [0.0; 6];
    for (name, g) in &groups {
        let r = [g.ms, g.ours, g.by_ours, g.title, g.by_title, g.by_none];
        sum.iter_mut().zip(r).for_each(|(s, v)| *s += v);
        row(&mut o, name, r, g.threads, g.samples);
    }
    let threads = groups.iter().map(|g| g.1.threads).sum();
    row(&mut o, "**all**", sum, threads, samples);

    // Every thread as one group, first.
    let mut whole = p.clone();
    whole
        .threads
        .values_mut()
        .for_each(|t| t.group = ALL.into());
    let whole = self::groups(&whole, names);
    let shown = groups.iter().filter(|g| g.1.ms >= total * 0.005);
    for (name, g) in whole.iter().chain(shown) {
        let ms = |v: f64| format!("{:7.2}", v / per);
        let _ = writeln!(o, "\n## {name}: {:.1} {unit}\n", g.ms / per);
        let modules: Vec<String> = sorted(&g.modules)
            .iter()
            .filter(|m| m.1 >= g.ms * 0.002)
            .map(|(m, v)| format!("{m} {:.1}", v / per))
            .collect();
        let _ = writeln!(o, "Where it executes: {}", modules.join(", "));
        if g.unseen > 0.0 {
            let _ = writeln!(o, "Threads never caught running: {:.2}", g.unseen / per);
        }
        let mut threads: Vec<&Thread> = p
            .threads
            .values()
            .filter(|t| name == ALL || t.group == *name)
            .collect();
        threads.sort_by(|a, b| b.ms.total_cmp(&a.ms));
        let threads: Vec<String> = threads
            .iter()
            .take(8)
            .map(|t| {
                let who = if t.name.is_empty() {
                    "unnamed"
                } else {
                    &t.name
                };
                format!("{who} {:.1}", t.ms / per)
            })
            .collect();
        let _ = writeln!(o, "Busiest threads: {}", threads.join(", "));
        let _ = writeln!(
            o,
            "\nBy artix subsystem (the innermost function of ours, with what it calls outside artix.exe):\n\n```"
        );
        for (f, v) in sorted(&g.subsystems)
            .into_iter()
            .filter(|s| s.1 >= g.ms * 0.002)
        {
            let _ = writeln!(o, "{} {f}", ms(v));
        }
        let _ = writeln!(o, "```");
        if !g.functions.is_empty() {
            let _ = writeln!(o, "\nOur functions by their own time:\n\n```");
            for (f, e) in entries(&g.functions).into_iter().take(top) {
                let _ = writeln!(o, "{} {}", ms(e.ms), cut(f));
                let (inlined, callers) = (parts(&e.parts, e.ms, 4), parts(&e.callers, e.ms, 3));
                if !inlined.is_empty() {
                    let _ = writeln!(o, "          inlined in it: {inlined}");
                }
                if !callers.is_empty() {
                    let _ = writeln!(o, "          called by: {callers}");
                }
            }
            let _ = writeln!(o, "```");
        }
        if !g.within.is_empty() {
            let _ = writeln!(
                o,
                "\nOur functions with everything they call (a function is counted in each one above it, so these do not add up):\n\n```"
            );
            for (f, v) in sorted(&g.within).into_iter().take(top * 2) {
                let _ = writeln!(o, "{} {}", ms(v), cut(f));
            }
            let _ = writeln!(o, "```");
        }
        if !g.called.is_empty() {
            let _ = writeln!(
                o,
                "\nOutside artix.exe, by the function of ours that called:\n\n```"
            );
            for (f, e) in entries(&g.called).into_iter().take(top) {
                let _ = writeln!(
                    o,
                    "{} {}\n          in: {}",
                    ms(e.ms),
                    cut(f),
                    parts(&e.parts, e.ms, 5)
                );
            }
            let _ = writeln!(o, "```");
        }
        if !g.title_places.is_empty() {
            let _ = writeln!(
                o,
                "\nThe title's code by image and offset (not named: nothing of the title is read):\n\n```"
            );
            for (f, v) in sorted(&g.title_places).into_iter().take(top) {
                let _ = writeln!(o, "{} {f}", ms(v));
            }
            let _ = writeln!(o, "```");
        }
        if !g.system.is_empty() {
            let _ = writeln!(
                o,
                "\nWindows' functions by their own time (whoever called):\n\n```"
            );
            for (f, v) in sorted(&g.system).into_iter().take(top.min(12)) {
                let _ = writeln!(o, "{} {f}", ms(v));
            }
            let _ = writeln!(o, "```");
        }
    }
    o
}

/// The sample file of a run folder: in it, or where the run's log says.
fn find(arg: &str) -> Result<PathBuf> {
    let file = PathBuf::from(arg);
    if file.is_file() {
        return Ok(file);
    }
    let dir = crate::perf::run_folder(arg)?;
    let there = dir.join("cpu-sample.txt");
    if there.is_file() {
        return Ok(there);
    }
    for log in ["stderr.txt", "stdout.txt"] {
        let bytes = std::fs::read(dir.join(log)).unwrap_or_default();
        if let Some(file) = written_to(&String::from_utf8_lossy(&bytes)) {
            anyhow::ensure!(
                file.is_file(),
                "{} says the sample was written to {}, which is not there",
                log,
                file.display()
            );
            return Ok(file);
        }
    }
    bail!(
        "no cpu-sample.txt in {} and no \"ARTIX_CPU_SAMPLE: written to\" in its log: was the run made with ARTIX_CPU_SAMPLE, and did it last past the window?",
        dir.display()
    )
}

fn written_to(log: &str) -> Option<PathBuf> {
    let (_, rest) = log.rsplit_once("ARTIX_CPU_SAMPLE: written to ")?;
    let line = rest.lines().next()?;
    // (A coloured log may end the line with an escape.)
    let line = line.split('\u{1b}').next()?.trim();
    (!line.is_empty()).then(|| line.into())
}

/// Who calls the functions whose name holds `text`: per thread group, the
/// time under each such function by the three functions above it on the
/// stack (callers left to right), the largest first.
fn who(p: &Profile, names: &mut dyn Names, text: &str, top: usize) -> String {
    let frames = p.window.get("frames").copied().unwrap_or(0.0);
    let per = if frames > 0.0 { frames } else { 1.0 };
    let exe = p.modules.values().find(|m| m.kind == 'o');
    let mut known: HashMap<u32, String> = HashMap::new();
    let mut all: HashMap<(String, String), f64> = HashMap::new();
    for s in &p.samples {
        let (Some(t), Some(exe)) = (p.threads.get(&s.thread), exe) else {
            continue;
        };
        let ms = t.ms / f64::from(t.samples.max(1)) * f64::from(s.count);
        let module = s.module.and_then(|m| p.modules.get(&m));
        // Innermost first: the sampled place if it is ours, then its callers.
        let leaf = module.filter(|m| m.kind == 'o').map(|_| s.rva);
        let stack: Vec<String> = leaf
            .into_iter()
            .chain(s.callers.iter().copied())
            .map(|rva| {
                known
                    .entry(rva)
                    .or_insert_with(|| names.at(exe, rva).function)
                    .clone()
            })
            .collect();
        let Some(at) = stack.iter().position(|f| f.contains(text)) else {
            continue;
        };
        let short = |f: &String| f.chars().take(70).collect::<String>();
        let chain: Vec<String> = stack[at..].iter().take(4).map(short).collect();
        *all.entry((t.group.clone(), chain.join(" < "))).or_default() += ms;
    }
    let mut rows: Vec<_> = all.into_iter().collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut o = format!(
        "
## Who calls `{text}` (ms a frame; the function, then its callers)

```
"
    );
    for ((group, chain), ms) in rows.into_iter().take(top) {
        let _ = writeln!(o, "{:7.2} [{group}] {chain}", ms / per);
    }
    o + "```"
}

/// Where in the functions whose name holds `text` the samples lie: by the
/// function's own source line (what is inlined there counts at the line
/// that calls it) and the innermost function inlined, the largest first.
fn lines(p: &Profile, names: &mut symbols::Symbols, text: &str, top: usize) -> String {
    let frames = p.window.get("frames").copied().unwrap_or(0.0);
    let per = if frames > 0.0 { frames } else { 1.0 };
    let mut all: HashMap<String, f64> = HashMap::new();
    let mut known: HashMap<u32, Option<String>> = HashMap::new();
    for s in &p.samples {
        let (Some(t), Some(m)) = (
            p.threads.get(&s.thread),
            s.module.and_then(|m| p.modules.get(&m)),
        ) else {
            continue;
        };
        if m.kind != 'o' {
            continue;
        }
        let place = known.entry(s.rva).or_insert_with(|| {
            let here = names.at(m, s.rva);
            here.function.contains(text).then(|| {
                let line = names.line(m, s.rva).unwrap_or_else(|| "?".into());
                let inlined = here.inlined.map_or(String::new(), |i| {
                    format!("  [{}]", i.chars().take(90).collect::<String>())
                });
                format!("{line}{inlined}")
            })
        });
        if let Some(place) = place {
            *all.entry(place.clone()).or_default() +=
                t.ms / f64::from(t.samples.max(1)) * f64::from(s.count);
        }
    }
    let mut o = format!(
        "
## Lines of `{text}` (ms a frame, all threads)

```
"
    );
    for (place, ms) in sorted(&all).into_iter().take(top) {
        let _ = writeln!(o, "{:7.2} {place}", ms / per);
    }
    o + "```"
}

pub fn report(
    arg: &str,
    exe: Option<&Path>,
    top: usize,
    asked: Option<&str>,
    of: Option<&str>,
) -> Result<()> {
    let file = find(arg)?;
    let text = std::fs::read_to_string(&file).with_context(|| file.display().to_string())?;
    let profile = parse(&text).with_context(|| file.display().to_string())?;
    let exe = exe.map_or_else(|| PathBuf::from(&profile.exe), Path::to_path_buf);
    let (mut names, notes) = symbols::Symbols::new(&exe, &profile.symbols);
    if let Some(text) = of {
        println!("{}", lines(&profile, &mut names, text, top));
        return Ok(());
    }
    if let Some(text) = asked {
        println!("{}", who(&profile, &mut names, text, top));
        return Ok(());
    }
    println!("{}", render(&profile, &mut names, top, &notes));
    println!("(from {})", file.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "artix-cpu-sample 1\n\
        exe C:\\x\\artix.exe\n\
        symbols 00ff\n\
        window from 120.0 seconds 5.000 frames 100 hz 250 rounds 1250 own_ms 50.0\n\
        module 0 o 1000 2000 5 artix.exe\n\
        module 1 t 0 0 0 artix-image-0011.dll\n\
        module 2 n 5000 1000 6 ntdll.dll\n\
        module 3 p 9000 1000 7 nvwgf2umx.dll\n\
        module 4 p a000 1000 7 D3D12Core.dll\n\
        thread 0 11 1000.000 10 title other|\n\
        thread 1 12 400.000 4 list translation (artix-list)|artix-list-0\n\
        thread 2 13 50.000 0 other of ours|artix-x\n\
        s 0 4 1 abc - t\n\
        s 0 1 1 def - t\n\
        s 0 2 0 10 - t 30\n\
        s 0 1 2 100 - t\n\
        s 0 1 3 0 4 m 20 30\n\
        s 0 1 2 100 2 x 40 30\n\
        s 1 3 0 11 - m\n\
        s 1 1 - 0 - x\n";

    struct Fake;

    impl Names for Fake {
        fn at(&mut self, module: &Module, rva: u32) -> Named {
            let (function, inlined) = match (module.kind, rva) {
                ('o', 0x10 | 0x11) => ("artix_gpu::list::decode", Some("hot::loop")),
                ('o', 0x20) => ("artix_gpu::queue::send", None),
                ('o', 0x30) => ("artix_gpu::queue::execute", None),
                ('o', 0x40) => ("alloc::vec::push", None),
                ('n', 0x100) => ("ntdll!RtlAllocateHeap", None),
                _ => panic!("{module:?} {rva:#x} is not to be named"),
            };
            Named {
                function: function.into(),
                inlined: inlined.map(Into::into),
            }
        }
    }

    #[test]
    fn a_sample_file_becomes_a_report() {
        let p = parse(FILE).unwrap();
        assert_eq!((p.threads.len(), p.samples.len()), (3, 8));
        let text = render(&p, &mut Fake, 20, &["a note".into()]);
        // (1450 ms of 100 frames; the title other group's ten samples are 1 ms a frame each.)
        for part in [
            "All threads together 14.5 ms a frame; the sampler itself took 0.5 more",
            "100 frames (50.0 ms each)",
            "- **a note**",
            "| title other | 1 | 10 | 10.0 | 2.0 | 2.0 | 5.0 | 1.0 | 0.0 |",
            "| list translation (artix-list) | 1 | 4 | 4.0 | 3.0 | 0.0 | 0.0 | 0.0 | 1.0 |",
            "| **all** | 3 | 14 | 14.5 | 5.0 | 2.0 | 5.0 | 1.0 | 1.0 |",
            "   2.00 artix_gpu::list::decode\n          inlined in it: hot::loop 100 %\n          called by: artix_gpu::queue::execute 100 %",
            "   1.00 artix_gpu::queue::send\n          in: D3D12Core > nvwgf2umx.dll 100 %",
            // The vector's growth is charged to the function that pushed.
            "   1.00 artix_gpu::queue::execute\n          in: ntdll!RtlAllocateHeap 100 %",
            "   2.00 ntdll!RtlAllocateHeap",
            // With what it calls: its own sample, the driver's under `send`, the heap's under the push.
            "   4.00 artix_gpu::queue::execute
",
            "   3.00 artix_gpu::list::decode
```",
            "Threads never caught running: 0.50",
            // The title's code by offset; every thread together first, with its subsystems.
            "   4.00 artix-image-0011+0xabc\n   1.00 artix-image-0011+0xdef\n```",
            "## all threads: 14.5 ms a frame",
            "   5.00 (the title's code)\n   5.00 artix_gpu::list\n   2.00 artix_gpu::queue\n   1.00 (called by the title's code)\n   1.00 (no function of ours)\n```",
        ] {
            assert!(text.contains(part), "{part:?} is not in\n{text}");
        }
    }

    #[test]
    fn functions_go_to_their_subsystem() {
        for (name, want) in [
            ("artix_gpu::host::Host::submit", "artix_gpu::host"),
            ("artix::run::main", "artix::run"),
            (
                "<artix_gpu::list::Foo as core::ops::drop::Drop>::drop",
                "artix_gpu::list",
            ),
            (
                "core::ops::function::FnOnce::call_once<artix_hle::modules::closure_env$0>",
                "artix_hle::modules",
            ),
            ("artix_gpu::Device::new", "artix_gpu"),
            ("tracing_subscriber::fmt::x", "tracing_subscriber"),
            ("artix.exe+0x1234", "artix"),
        ] {
            assert_eq!(subsystem(name), want, "{name}");
        }
    }

    #[test]
    fn other_files_and_broken_lines_are_refused() {
        assert!(parse("").is_err());
        assert!(parse("artix-cpu-sample 2\n").is_err());
        assert!(parse("artix-cpu-sample 1\ns 0 x 0 0 - t\n").is_err());
        assert!(parse("artix-cpu-sample 1\nlater 1 2 3\n").is_ok());
    }

    #[test]
    fn closures_of_ours_are_ours_and_long_names_are_cut() {
        assert!(library("alloc::vec::Vec<u8>::push"));
        assert!(library("memcpy"));
        assert!(!library("artix_gpu::list::decode"));
        assert!(!library(
            "core::ops::function::FnOnce::call_once<artix_gpu::x::closure_env$0>"
        ));
        assert_eq!(cut("short"), "short");
        assert_eq!(cut(&"x".repeat(300)).len(), 163);
    }

    #[test]
    fn the_file_is_found_by_the_log() {
        let log = "x\n WARN ARTIX_CPU_SAMPLE: written to C:\\a b\\cpu.txt\u{1b}[0m\r\nmore\n";
        assert_eq!(written_to(log), Some("C:\\a b\\cpu.txt".into()));
        assert_eq!(written_to("nothing"), None);
        let dir = std::env::temp_dir().join(format!("xtask-cpu-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cpu-sample.txt");
        std::fs::write(&file, FILE).unwrap();
        assert_eq!(find(&dir.to_string_lossy()).unwrap(), file);
        assert_eq!(find(&file.to_string_lossy()).unwrap(), file);
        std::fs::remove_file(&file).unwrap();
        assert!(find(&dir.to_string_lossy()).is_err());
        std::fs::remove_dir(&dir).unwrap();
    }
}
