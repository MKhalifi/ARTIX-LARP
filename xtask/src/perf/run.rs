//! One harness run folder boiled down to warm-part statistics.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use super::json::{self, Value};
use super::parse::{self, LogLine};

#[derive(Debug, Clone, PartialEq)]
pub struct Stat {
    pub n: usize,
    pub median: f64,
    pub p10: f64,
    pub p90: f64,
    pub first: f64,
    pub last: f64,
    /// Change per second between the first and last sample, for counters
    /// that only grow ("since the start", RT build totals).
    pub rate: Option<f64>,
}

impl Stat {
    pub fn of(samples: &[(f64, f64)], cumulative: bool) -> Option<Stat> {
        let mut v: Vec<f64> = samples
            .iter()
            .map(|s| s.1)
            .filter(|x| x.is_finite())
            .collect();
        if v.is_empty() {
            return None;
        }
        v.sort_by(f64::total_cmp);
        let finite: Vec<&(f64, f64)> = samples.iter().filter(|s| s.1.is_finite()).collect();
        let (f, l) = (finite[0], finite[finite.len() - 1]);
        let rate = (cumulative && l.0 > f.0).then(|| (l.1 - f.1) / (l.0 - f.0));
        Some(Stat {
            n: v.len(),
            median: pct(&v, 50.0),
            p10: pct(&v, 10.0),
            p90: pct(&v, 90.0),
            first: f.1,
            last: l.1,
            rate,
        })
    }

    /// The number a diff compares: the rate for counters, else the median.
    pub fn headline(&self) -> f64 {
        self.rate.unwrap_or(self.median)
    }
}

/// Percentile with linear interpolation over sorted values.
pub fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.len() == 1 {
        return sorted[0];
    }
    let x = p / 100.0 * (sorted.len() - 1) as f64;
    let (lo, hi) = (x.floor() as usize, x.ceil() as usize);
    sorted[lo] + (sorted[hi] - sorted[lo]) * (x - lo as f64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    Frame,
    Cpu,
    Gpu,
    Rt,
    Memory,
    Other,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::Frame => "Frame rate",
            Section::Cpu => "CPU breakdown",
            Section::Gpu => "GPU pipelines",
            Section::Rt => "Ray tracing",
            Section::Memory => "Video and host memory",
            Section::Other => "Other periodic fields",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Metric {
    pub section: Section,
    /// `target · kind`, e.g. `host · the relay per frame (DILIH_RELAY=#)`.
    pub group: String,
    pub name: String,
    pub stat: Stat,
}

impl Metric {
    pub fn key(&self) -> String {
        if self.group.is_empty() {
            self.name.clone()
        } else {
            format!("{} › {}", self.group, self.name)
        }
    }
}

#[derive(Debug, Clone)]
pub struct Pipe {
    pub name: String,
    /// Card ms per frame averaged over the warm profile blocks (a block where
    /// it was not in the top list counts as 0).
    pub ms: f64,
    pub share: f64,
    pub seen: usize,
    pub runs: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Run {
    pub dir: PathBuf,
    pub id: String,
    pub tag: String,
    pub started: String,
    pub commit: String,
    pub build_commit: String,
    pub note: String,
    pub ended_by: String,
    pub wall_seconds: Option<f64>,
    pub from_secs: f64,
    pub log_secs: f64,
    pub warm_secs: f64,
    /// The run ended before the asked-for warm part: its numbers are loading.
    pub short: bool,
    pub metrics: Vec<Metric>,
    pub card_ms: Option<Stat>,
    pub profile_blocks: usize,
    pub pipelines: Vec<Pipe>,
    pub families: Vec<Pipe>,
    /// Switch name -> value: meta.json env (ARTIX_* folded into DILIH_*),
    /// launcher, launcher args, console.
    pub settings: BTreeMap<String, String>,
    /// What the launcher script at the run's commit sets (`?`: only with some
    /// option or PC); meta.json keeps only their count. Empty without git.
    pub launcher_defaults: BTreeMap<String, String>,
    /// Switch values the log itself prints (some are hints, not values).
    pub log_switches: BTreeMap<String, String>,
    /// kind -> (whole run, warm part)
    pub warnings: Vec<(String, usize, usize)>,
    pub notes: Vec<String>,
}

impl Run {
    pub fn metric(&self, group: &str, name: &str) -> Option<&Stat> {
        self.metrics
            .iter()
            .find(|m| m.group == group && m.name == name)
            .map(|m| &m.stat)
    }

    /// Looks a metric up by a fragment of its group and its exact name.
    pub fn find(&self, group_part: &str, name: &str) -> Option<&Stat> {
        self.metrics
            .iter()
            .find(|m| m.group.contains(group_part) && m.name == name)
            .map(|m| &m.stat)
    }
}

pub const FRAME_LINE: &str = "host · frame line";

/// Friendly names for the frame line's main fields.
pub const FRAME_NAMES: &[(&str, &str)] = &[
    ("_ fps", "fps"),
    ("_ ms/frame", "frame ms"),
    ("_ preparing", "preparing ms"),
    ("copies _ ms # MB", "copies ms"),
    ("copies # ms _ MB", "copies MB"),
    ("textures _ ms # MB", "textures ms"),
    ("textures # ms _ MB", "textures MB"),
    ("_ on the GPU", "GPU wait ms (on the GPU)"),
    ("_ copying back # MB", "copy-back ms"),
    ("# copying back _ MB", "copy-back MB"),
];

/// Kinds that describe where CPU time goes (submit stages, threads).
const CPU_HINTS: &[&str] = &[
    "submitting thread",
    "submissions prepared",
    "submissions sent ahead",
    "list calls translated",
    "the relay per frame",
    "graphics heap mirror",
    "texture refreshes",
    "the card's clock",
    "write faults per frame",
    "usual frame",
    "of the waiting for the card",
    "heap hooks",
    "landing per frame",
    "read-backs and lists",
    "evenness",
    "frame times",
    "present pace",
    "thread",
];

fn section_of(target: &str, kind: &str) -> Section {
    let k = kind.to_ascii_lowercase();
    if target.contains("hwrt") || target.contains("dxr") || k.starts_with("native rt") {
        Section::Rt
    } else if kind == "frame line" || CPU_HINTS.iter().any(|h| k.contains(h)) {
        Section::Cpu
    } else if [
        "vidbook", "census", "governor", "resource", "memory", "lowvram",
    ]
    .iter()
    .any(|t| target.contains(t))
        || k.contains("memory")
    {
        Section::Memory
    } else {
        Section::Other
    }
}

fn is_cumulative(target: &str, kind: &str, name: &str, samples: &[(f64, f64)]) -> bool {
    let text = format!("{kind} {name}");
    let counter = target.contains("hwrt") && !name.contains("live") && !name.contains("MB");
    let hinted = text.contains("since the start") || text.contains("so far") || counter;
    hinted && samples.len() >= 2 && samples.windows(2).all(|w| w[1].1 >= w[0].1)
}

/// Resolves a run argument: a folder, or a tag fragment looked up under the
/// harness runs folder (the newest match wins).
pub fn resolve(arg: &str) -> anyhow::Result<PathBuf> {
    let p = PathBuf::from(arg);
    if p.is_dir() {
        return Ok(p);
    }
    let root = runs_root();
    let mut hits: Vec<PathBuf> = fs::read_dir(&root)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    hits.retain(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.contains(arg))
    });
    hits.sort();
    hits.pop().ok_or_else(|| {
        anyhow::anyhow!(
            "no run folder {arg} (nor one whose name holds it under {})",
            root.display()
        )
    })
}

pub fn runs_root() -> PathBuf {
    if let Some(d) = std::env::var_os("DILIH_RUNS_DIR") {
        return d.into();
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .unwrap_or_default();
    Path::new(&home).join("xcl-harness").join("runs")
}

#[derive(Default)]
struct Series {
    order: Vec<(Section, String, String, String)>,
    index: HashMap<(String, String), usize>,
    samples: Vec<Vec<(f64, f64)>>,
}

impl Series {
    fn push(&mut self, section: Section, target: &str, group: &str, name: &str, t: f64, v: f64) {
        let key = (group.to_string(), name.to_string());
        let i = *self.index.entry(key).or_insert_with(|| {
            self.order.push((
                section,
                target.to_string(),
                group.to_string(),
                name.to_string(),
            ));
            self.samples.push(Vec::new());
            self.samples.len() - 1
        });
        self.samples[i].push((t, v));
    }
}

#[derive(Default)]
struct Profile {
    blocks: usize,
    card: Vec<(f64, f64)>,
    pipes: HashMap<String, (f64, usize, f64)>,
    fams: HashMap<String, (f64, usize, f64)>,
}

impl Profile {
    /// `pipeline #1: 1.37 ms a frame (4.0 %) in 1.0 runs, ... the longest 1.93 ms: compute CS_X [compute 34fb]`
    fn entry(&mut self, msg: &str, family: bool) {
        let Some((head, name)) = msg.rsplit_once(" ms: ") else {
            return;
        };
        let body = head.split_once(": ").map_or(head, |(_, b)| b);
        let nums = parse::number_spans(body);
        let Some(&(_, _, ms)) = nums.first() else {
            return;
        };
        let runs = body
            .find(" runs")
            .and_then(|i| parse::number_spans(&body[..i]).last().map(|s| s.2))
            .unwrap_or(f64::NAN);
        let map = if family {
            &mut self.fams
        } else {
            &mut self.pipes
        };
        let e = map.entry(name.trim().to_string()).or_insert((0.0, 0, 0.0));
        e.0 += ms;
        e.1 += 1;
        if runs.is_finite() {
            e.2 += runs;
        }
    }

    fn top(map: &HashMap<String, (f64, usize, f64)>, blocks: usize, card: f64) -> Vec<Pipe> {
        let blocks = blocks.max(1) as f64;
        let mut v: Vec<Pipe> = map
            .iter()
            .map(|(name, &(sum, seen, runs))| {
                let ms = sum / blocks;
                Pipe {
                    name: name.clone(),
                    ms,
                    share: if card > 0.0 {
                        ms / card * 100.0
                    } else {
                        f64::NAN
                    },
                    seen,
                    runs: runs / seen.max(1) as f64,
                }
            })
            .collect();
        v.sort_by(|a, b| b.ms.total_cmp(&a.ms).then_with(|| a.name.cmp(&b.name)));
        v
    }
}

pub fn load(dir: &Path, from_secs: f64) -> anyhow::Result<Run> {
    let mut run = Run {
        dir: dir.to_path_buf(),
        from_secs,
        ..Default::default()
    };
    run.id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?")
        .to_string();
    // <YYYYMMDD-HHMMSS-TAG>
    let parts: Vec<&str> = run.id.splitn(3, '-').collect();
    if parts.len() == 3 && parts[0].len() == 8 && parts[0].chars().all(|c| c.is_ascii_digit()) {
        let (d, t) = (parts[0], parts[1]);
        if t.len() == 6 {
            run.started = format!(
                "{}-{}-{} {}:{}:{}",
                &d[..4],
                &d[4..6],
                &d[6..],
                &t[..2],
                &t[2..4],
                &t[4..]
            );
        }
        run.tag = parts[2].to_string();
    } else {
        run.tag = run.id.clone();
    }
    read_meta(&mut run);
    if let Ok(out) = fs::read_to_string(dir.join("stdout.txt")) {
        // first line: `dilih        7fce6783` (or `artix ...` before the rename)
        if let Some(first) = out.lines().next() {
            let mut w = first.split_whitespace();
            if let (Some("dilih" | "artix"), Some(c)) = (w.next(), w.next()) {
                run.build_commit = c.to_string();
            }
        }
    }

    let mut series = Series::default();
    let mut profile = Profile::default();
    let mut warn_counts: HashMap<String, (usize, usize)> = HashMap::new();
    let mut warm_t: Vec<f64> = Vec::new();
    let mut t0 = None;
    let mut t_end = 0.0;
    match fs::read(dir.join("stderr.txt")) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            // Two passes keep the fallback for short runs simple: the first
            // finds the log's time span, the second collects.
            for raw in text.lines() {
                if let Some(l) = parse::parse_log_line(&parse::strip_ansi(raw)) {
                    t0.get_or_insert(l.t);
                    t_end = l.t;
                }
            }
            let t0 = t0.unwrap_or(0.0);
            run.log_secs = t_end - t0;
            let mut from = from_secs;
            if run.log_secs < from_secs + 10.0 {
                from = (run.log_secs / 2.0).max(0.0);
                run.short = true;
                run.notes.push(format!(
                    "the log covers only {:.0} s; the warm part is taken from {:.0} s instead of {:.0} s",
                    run.log_secs, from, from_secs
                ));
            }
            run.from_secs = from;
            for raw in text.lines() {
                let clean = parse::strip_ansi(raw);
                let Some(l) = parse::parse_log_line(&clean) else {
                    continue;
                };
                let rel = l.t - t0;
                let warm = rel >= from;
                collect_line(
                    &l,
                    rel,
                    warm,
                    &mut run,
                    &mut series,
                    &mut profile,
                    &mut warn_counts,
                );
                if warm {
                    warm_t.push(rel);
                }
            }
        }
        Err(e) => run.notes.push(format!("no stderr.txt ({e})")),
    }
    run.warm_secs = match (warm_t.first(), warm_t.last()) {
        (Some(a), Some(b)) => b - a,
        _ => 0.0,
    };

    // Captions (one a second).
    let mut caps: [Vec<(f64, f64)>; 6] = Default::default();
    match fs::read_to_string(dir.join("shots.log")) {
        Ok(text) => {
            for c in text
                .lines()
                .filter_map(parse::parse_caption)
                .filter(|c| c.t >= run.from_secs)
            {
                for (i, v) in [c.fps, c.ms, c.draws, c.mem, c.ws, c.free]
                    .into_iter()
                    .enumerate()
                {
                    if let Some(v) = v {
                        caps[i].push((c.t, v));
                    }
                }
            }
        }
        Err(e) => run.notes.push(format!("no shots.log ({e})")),
    }
    let cap_names = [
        (Section::Frame, "fps (captions)"),
        (Section::Frame, "frame ms (captions)"),
        (Section::Frame, "draws (captions)"),
        (Section::Memory, "process committed MB (captions)"),
        (Section::Memory, "process working set MB (captions)"),
        (Section::Memory, "free RAM MB (captions)"),
    ];
    for (i, (section, name)) in cap_names.into_iter().enumerate() {
        if let Some(stat) = Stat::of(&caps[i], false) {
            run.metrics.push(Metric {
                section,
                group: String::new(),
                name: name.into(),
                stat,
            });
        }
    }
    // The frame line's fps and ms also belong in the frame table.
    for (from, to) in [
        ("_ fps", "fps (frame line)"),
        ("_ ms/frame", "frame ms (frame line)"),
    ] {
        if let Some(&i) = series
            .index
            .get(&(FRAME_LINE.to_string(), from.to_string()))
            && let Some(stat) = Stat::of(&series.samples[i], false)
        {
            run.metrics.push(Metric {
                section: Section::Frame,
                group: String::new(),
                name: to.into(),
                stat,
            });
        }
    }
    if series.index.keys().all(|(g, _)| g != FRAME_LINE) {
        run.notes.push(
            "no warm `dilih_gpu::host` frame lines (host=info logging off, or the run ended early)"
                .into(),
        );
    }

    for (i, (section, target, group, name)) in series.order.iter().enumerate() {
        let samples = &series.samples[i];
        let kind = group.split_once(" · ").map_or(group.as_str(), |(_, k)| k);
        let cumulative = is_cumulative(target, kind, name, samples);
        let name = if group == FRAME_LINE {
            FRAME_NAMES
                .iter()
                .find(|(g, _)| g == name)
                .map_or(name.clone(), |(_, f)| f.to_string())
        } else {
            name.clone()
        };
        if let Some(stat) = Stat::of(samples, cumulative) {
            run.metrics.push(Metric {
                section: *section,
                group: group.clone(),
                name,
                stat,
            });
        }
    }

    run.card_ms = Stat::of(&profile.card, false);
    run.profile_blocks = profile.blocks;
    let card = run.card_ms.as_ref().map_or(0.0, |s| s.median);
    run.pipelines = Profile::top(&profile.pipes, profile.blocks, card);
    run.families = Profile::top(&profile.fams, profile.blocks, card);

    let mut w: Vec<(String, usize, usize)> = warn_counts
        .into_iter()
        .map(|(k, (a, b))| (k, a, b))
        .collect();
    w.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    run.warnings = w;
    Ok(run)
}

fn collect_line(
    l: &LogLine<'_>,
    rel: f64,
    warm: bool,
    run: &mut Run,
    series: &mut Series,
    profile: &mut Profile,
    warns: &mut HashMap<String, (usize, usize)>,
) {
    if matches!(l.level, "WARN" | "ERROR") {
        let kind = format!("{} {}", l.level, parse::warning_kind(l.target, l.msg));
        let e = warns.entry(kind).or_insert((0, 0));
        e.0 += 1;
        if warm {
            e.1 += 1;
        }
        return;
    }
    if l.msg.contains("DILIH_") || l.msg.contains("ARTIX_") {
        for (k, v) in parse::switch_mentions(l.msg) {
            run.log_switches.entry(k).or_insert(v);
        }
    }
    if !warm {
        return;
    }
    let target = parse::short_target(l.target);
    let msg = parse::norm_switch_names(l.msg);
    if target.ends_with("psoprof") {
        let m = msg.trim_start();
        if m.starts_with("pipeline #") {
            profile.entry(m, false);
            return;
        }
        if m.starts_with("pipeline family:") {
            profile.entry(m, true);
            return;
        }
        if m.starts_with("pipeline profile per frame") {
            profile.blocks += 1;
            if let Some((_, rest)) = m.split_once("): ")
                && let Some(&(_, _, ms)) = parse::number_spans(rest).first()
            {
                profile.card.push((rel, ms));
            }
        }
    }
    let (kind, rest) = parse::split_kind(&msg);
    let section = section_of(&target, &kind);
    let group = format!("{target} · {kind}");
    for (name, v) in parse::numeric_fields(rest) {
        series.push(section, &target, &group, &name, rel, v);
    }
    if section == Section::Rt {
        for (name, v) in parse::kv_fields(rest) {
            series.push(section, &target, &group, &name, rel, v);
        }
    }
}

fn read_meta(run: &mut Run) {
    let meta = fs::read_to_string(run.dir.join("meta.json"))
        .ok()
        .and_then(|t| json::parse(&t));
    let Some(meta) = meta else {
        run.notes.push("no readable meta.json".into());
        return;
    };
    let s = |k: &str| meta.get(k).map(Value::text).unwrap_or_default();
    run.commit = s("commit");
    run.note = s("note");
    run.ended_by = s("ended_by");
    run.wall_seconds = match meta.get("wall_seconds") {
        Some(Value::Num(n)) => Some(*n),
        _ => None,
    };
    if let Some(Value::Obj(env)) = meta.get("env") {
        for (k, v) in env {
            let k = parse::norm_switch_names(k).into_owned();
            if matches!(
                k.as_str(),
                "DILIH_DATA_DIR" | "DILIH_PRESS_FILE" | "DILIH_GAME_DIR"
            ) {
                continue;
            }
            run.settings.insert(k, v.text());
        }
    }
    for k in [
        "launcher",
        "console",
        "launcher_settings",
        "seconds",
        "layer",
    ] {
        if let Some(v) = meta.get(k).filter(|v| !matches!(v, Value::Null)) {
            run.settings.insert(format!("meta.{k}"), v.text());
        }
    }
    for a in s("launcher_args").split_whitespace() {
        run.settings.insert(format!("launcher {a}"), "on".into());
    }
    if let Some(st) = fs::read_to_string(run.dir.join("status.json"))
        .ok()
        .and_then(|t| json::parse(&t))
        && run.ended_by.is_empty()
    {
        run.ended_by = st
            .get("ending")
            .or_else(|| st.get("state"))
            .map(Value::text)
            .unwrap_or_default();
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A small synthetic run folder (no game data: invented numbers in the
    /// layer's line shapes).
    pub fn fake_run(name: &str, prep: [f64; 3], fps: f64, extra_env: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("perfreport-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut log = String::new();
        log.push_str("2026-12-03T05:00:00.000000Z  INFO dilih_gpu::host: host D3D12 device ready (DILIH_RELAY=1)\n");
        for (i, p) in [5.0, 100.0, 130.0, 135.0, 140.0].iter().enumerate() {
            let pr = if i < 2 { 1.0 } else { prep[i - 2] };
            log.push_str(&format!(
                "\u{1b}[2m2026-12-03T05:{:02}:{:02}.000000Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m dilih_gpu::host: {fps} fps, {:.1} ms/frame ({pr} preparing: copies 10.0 ms 20.0 MB, textures 2.0 ms 30.0 MB; 0.1 on the GPU; 5.0 copying back 1.0 MB; outside the submission path: write faults taken 900.0 taking 2.50 ms, all threads), 6000 draws/frame\n",
                (*p as i64) / 60,
                (*p as i64) % 60,
                1000.0 / fps
            ));
            log.push_str(&format!(
                "2026-12-03T05:{:02}:{:02}.100000Z  INFO dilih_gpu::host: the submitting thread's turn per frame: 5.{i} ms waiting for the submission lock, 18.0 in the lists' steps\n",
                (*p as i64) / 60,
                (*p as i64) % 60
            ));
            log.push_str(&format!(
                "2026-12-03T05:{:02}:{:02}.200000Z  INFO dilih_gpu::host::psoprof: pipeline profile per frame (DILIH_PSO_PROF, 5.0 s, 100 frames): 30.00 ms of the card's time in 3000 runs over 100.0 lists\n\
                 2026-12-03T05:{:02}:{:02}.200000Z  INFO dilih_gpu::host::psoprof:   pipeline #1: 3.00 ms a frame (10.0 %) in 2.0 runs, 1.5 ms each, the longest 2.00 ms: compute CS_Big_1234abcd [compute 00aa]\n\
                 2026-12-03T05:{:02}:{:02}.200000Z  INFO dilih_gpu::host::psoprof:   pipeline family: 4.50 ms a frame (15.0 %) in 9.0 runs of 3 pipelines, the longest run 2.00 ms: compute CS_Big\n",
                (*p as i64) / 60,
                (*p as i64) % 60,
                (*p as i64) / 60,
                (*p as i64) % 60,
                (*p as i64) / 60,
                (*p as i64) % 60
            ));
            log.push_str(&format!(
                "2026-12-03T05:{:02}:{:02}.300000Z  INFO dilih_gpu::hwrt: native RT: BLAS live {} (built {}, refit 0), TLAS live 5 (builds {}), AS memory 400 MB\n",
                (*p as i64) / 60,
                (*p as i64) % 60,
                100 + i,
                100 + 10 * i,
                50 * i
            ));
        }
        log.push_str("2026-12-03T05:02:21.000000Z  WARN dilih_gpu::device: a pipeline creation method that is not implemented slot=0x3c2 calls=4\n");
        log.push_str("this line is not a log line\n2026-12-03T05:02:22.000000Z  INFO dilih_gpu::texback: texture readback landed copied=3 bytes=4096\n");
        fs::write(dir.join("stderr.txt"), log).unwrap();
        let mut shots = String::new();
        for t in [3, 50, 121, 122, 123, 124] {
            shots.push_str(&format!(
                "  {t}.0s ok True 2458 x 1353 mem 7000 ws 4000 free 9000 :: DILIH | A Title | {fps} FPS | {:.1} ms | 6000 draws | WARMED UP\n",
                1000.0 / fps
            ));
        }
        shots.push_str("  125.0s no window\n");
        fs::write(dir.join("shots.log"), shots).unwrap();
        fs::write(
            dir.join("meta.json"),
            format!(
                r#"{{"commit": "abc1234", "env": {{"ARTIX_FRAME_LOG": "1"{extra_env}}}, "launcher": "scripts/dilih.ps1", "launcher_settings": 100, "launcher_args": "-ColourFirst -RayTracing", "ended_by": "stopped: measured", "wall_seconds": 150.0}}"#
            ),
        )
        .unwrap();
        fs::write(
            dir.join("stdout.txt"),
            "dilih        7fce6783\nbuild unknown\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn loads_a_synthetic_run() {
        let dir = fake_run("load", [20.0, 22.0, 24.0], 20.0, "");
        let run = load(&dir, 120.0).unwrap();
        assert_eq!(run.build_commit, "7fce6783");
        assert_eq!(run.commit, "abc1234");
        let prep = run.metric(FRAME_LINE, "preparing ms").unwrap();
        assert_eq!(
            (prep.n, prep.median, prep.first, prep.last),
            (3, 22.0, 20.0, 24.0)
        );
        assert!((prep.p10 - 20.4).abs() < 1e-9);
        assert_eq!(run.metric(FRAME_LINE, "copies MB").unwrap().median, 20.0);
        let fps = run
            .metrics
            .iter()
            .find(|m| m.name == "fps (captions)")
            .unwrap();
        assert_eq!(fps.stat.n, 4);
        let lock = run
            .find("submitting thread", "_ ms waiting for the submission lock")
            .unwrap();
        assert_eq!(lock.median, 5.3);
        assert_eq!(run.card_ms.as_ref().unwrap().median, 30.0);
        assert_eq!(run.profile_blocks, 3);
        assert_eq!(
            run.pipelines[0].name,
            "compute CS_Big_1234abcd [compute 00aa]"
        );
        assert!((run.pipelines[0].share - 10.0).abs() < 1e-9);
        assert_eq!(run.families[0].runs, 9.0);
        let built = run.find("native RT", "built _").unwrap();
        assert_eq!(built.rate, Some(2.0)); // 120 -> 140 built over 10 s
        assert_eq!(run.find("native RT", "BLAS live _").unwrap().rate, None);
        assert_eq!(
            run.settings.get("DILIH_FRAME_LOG").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            run.settings.get("launcher -RayTracing").map(String::as_str),
            Some("on")
        );
        assert_eq!(
            run.log_switches.get("DILIH_RELAY").map(String::as_str),
            Some("1")
        );
        assert_eq!(run.warnings.len(), 1);
        assert_eq!(run.warnings[0].1, 1);
        assert!(run.notes.is_empty(), "{:?}", run.notes);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_run_falls_back_and_missing_files_are_notes() {
        let dir =
            std::env::temp_dir().join(format!("perfreport-test-{}-empty", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stderr.txt"), "2026-12-03T05:00:00Z  INFO dilih_gpu::host: 30.0 fps, 33.3 ms/frame (10.0 preparing: copies 1.0 ms 2.0 MB)\n2026-12-03T05:00:40Z  INFO dilih_gpu::host: 31.0 fps, 32.3 ms/frame (11.0 preparing: copies 1.0 ms 2.0 MB)\n").unwrap();
        let run = load(&dir, 120.0).unwrap();
        assert_eq!(run.from_secs, 20.0);
        assert_eq!(run.metric(FRAME_LINE, "preparing ms").unwrap().median, 11.0);
        assert!(run.notes.iter().any(|n| n.contains("shots.log")));
        assert!(run.notes.iter().any(|n| n.contains("meta.json")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn percentiles() {
        let v = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(pct(&v, 50.0), 3.0);
        assert_eq!(pct(&v, 10.0), 1.4);
        assert_eq!(pct(&[7.0], 90.0), 7.0);
        let s = Stat::of(&[(0.0, f64::NAN), (1.0, 2.0)], false).unwrap();
        assert_eq!(s.n, 1);
    }
}
