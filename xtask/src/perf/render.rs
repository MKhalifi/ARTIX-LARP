//! Markdown and JSON output for perf-report, perf-diff and perf-trend.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::json::{Value, quote};
use super::run::{FRAME_LINE, Metric, Pipe, Run, Section, Stat};

pub fn num(v: f64) -> String {
    if !v.is_finite() {
        return "-".into();
    }
    let a = v.abs();
    if a >= 100.0 {
        format!("{v:.0}")
    } else if a >= 10.0 {
        format!("{v:.1}")
    } else if v == 0.0 {
        "0".into()
    } else {
        format!("{v:.2}")
    }
}

fn signed(v: f64) -> String {
    if !v.is_finite() {
        return "-".into();
    }
    let s = num(v);
    if v > 0.0 { format!("+{s}") } else { s }
}

fn pct_change(a: f64, b: f64) -> String {
    if a == 0.0 || !a.is_finite() || !b.is_finite() {
        return "".into();
    }
    format!("{:+.0}%", (b - a) / a.abs() * 100.0)
}

fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn is_zero(s: &Stat) -> bool {
    s.median == 0.0 && s.p10 == 0.0 && s.p90 == 0.0 && s.last == 0.0
}

/// Display order: the frame line's named fields first, then everything else
/// in the order the log gave them.
fn frame_line_rank(m: &Metric) -> usize {
    super::run::FRAME_NAMES
        .iter()
        .position(|(_, f)| *f == m.name)
        .unwrap_or(usize::MAX)
}

fn stat_table(out: &mut String, rows: &[&Metric], all: bool) {
    let shown: Vec<&&Metric> = rows.iter().filter(|m| all || !is_zero(&m.stat)).collect();
    let hidden = rows.len() - shown.len();
    if shown.is_empty() {
        let _ = writeln!(out, "_all {} fields zero_\n", rows.len());
        return;
    }
    out.push_str(
        "| field | median | p10 | p90 | last | per s | n |\n|---|---:|---:|---:|---:|---:|---:|\n",
    );
    for m in shown {
        let s = &m.stat;
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} |",
            cell(&m.name),
            num(s.median),
            num(s.p10),
            num(s.p90),
            num(s.last),
            s.rate.map(num).unwrap_or_default(),
            s.n
        );
    }
    if hidden > 0 {
        let _ = writeln!(
            out,
            "\n_{hidden} fields that stayed 0 not shown (--all shows them)_"
        );
    }
    out.push('\n');
}

fn grouped(out: &mut String, run: &Run, section: Section, all: bool) {
    let mut groups: Vec<&str> = Vec::new();
    for m in run.metrics.iter().filter(|m| m.section == section) {
        if !groups.contains(&m.group.as_str()) {
            groups.push(&m.group);
        }
    }
    if groups.is_empty() {
        out.push_str("_no lines of this kind in the warm part_\n\n");
    }
    for g in groups {
        let mut rows: Vec<&Metric> = run
            .metrics
            .iter()
            .filter(|m| m.section == section && m.group == g)
            .collect();
        if g == FRAME_LINE {
            rows.sort_by_key(|m| frame_line_rank(m));
        }
        let title = if g.is_empty() { "captions" } else { g };
        let _ = writeln!(out, "### {}\n", cell(title));
        stat_table(out, &rows, all);
    }
}

fn pipe_table(out: &mut String, title: &str, pipes: &[Pipe], blocks: usize) {
    let _ = writeln!(out, "### Top {} {title}\n", pipes.len().min(20));
    if pipes.is_empty() {
        out.push_str("_none_\n\n");
        return;
    }
    out.push_str("| # | name | ms/frame | share | runs/frame | in blocks |\n|---:|---|---:|---:|---:|---:|\n");
    for (i, p) in pipes.iter().take(20).enumerate() {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {:.1}% | {} | {}/{} |",
            i + 1,
            cell(&p.name),
            num(p.ms),
            p.share,
            num(p.runs),
            p.seen,
            blocks
        );
    }
    out.push('\n');
}

fn header(run: &Run) -> String {
    let mut s = format!(
        "commit `{}`",
        if run.commit.is_empty() {
            "?"
        } else {
            &run.commit
        }
    );
    if !run.build_commit.is_empty()
        && !run.commit.starts_with(&run.build_commit)
        && !run.build_commit.starts_with(&run.commit)
    {
        let _ = write!(s, " (binary built from `{}`)", run.build_commit);
    }
    if !run.started.is_empty() {
        let _ = write!(s, " · started {}", run.started);
    }
    if !run.ended_by.is_empty() {
        let _ = write!(s, " · ended: {}", run.ended_by);
    }
    if let Some(w) = run.wall_seconds {
        let _ = write!(s, " · wall {w:.0} s");
    }
    let _ = write!(
        s,
        " · log {:.0} s · warm part from {:.0} s ({:.0} s)",
        run.log_secs, run.from_secs, run.warm_secs
    );
    s
}

pub fn report_md(run: &Run, all: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# perf-report: {}\n\n{}\n", run.id, header(run));
    if !run.note.is_empty() {
        let _ = writeln!(out, "note: {}\n", run.note);
    }
    for n in &run.notes {
        let _ = writeln!(out, "> {n}");
    }
    if !run.notes.is_empty() {
        out.push('\n');
    }

    out.push_str("## Frame rate\n\n");
    let frame: Vec<&Metric> = run
        .metrics
        .iter()
        .filter(|m| m.section == Section::Frame)
        .collect();
    stat_table(&mut out, &frame, true);

    out.push_str("## CPU breakdown\n\nPer-frame ms unless the field says otherwise; `_` marks the number the row is about.\n\n");
    grouped(&mut out, run, Section::Cpu, all);

    out.push_str("## GPU pipelines\n\n");
    match &run.card_ms {
        Some(c) => {
            let _ = writeln!(
                out,
                "Total card time: **{} ms/frame** (p10 {}, p90 {}) over {} profile blocks. Shares are of that total; a pipeline outside a block's top list counts 0 there.\n",
                num(c.median),
                num(c.p10),
                num(c.p90),
                run.profile_blocks
            );
        }
        None => out
            .push_str("_no pipeline profile in the warm part (DILIH_PSO_PROF=1 turns it on)_\n\n"),
    }
    pipe_table(&mut out, "pipelines", &run.pipelines, run.profile_blocks);
    pipe_table(
        &mut out,
        "pipeline families",
        &run.families,
        run.profile_blocks,
    );

    out.push_str("## Ray tracing\n\n");
    grouped(&mut out, run, Section::Rt, all);
    out.push_str("## Video and host memory\n\n");
    grouped(&mut out, run, Section::Memory, all);

    out.push_str("## Switch settings\n\n");
    out.push_str("| switch | value |\n|---|---|\n");
    for (k, v) in &run.settings {
        let _ = writeln!(out, "| {} | `{}` |", cell(k), cell(v));
    }
    let _ = writeln!(
        out,
        "\n<details><summary>{} switch values the log prints (some are hints such as \"=0 leaves it out\", not the value in force)</summary>\n",
        run.log_switches.len()
    );
    for (k, v) in &run.log_switches {
        let _ = writeln!(out, "- {k}={v}");
    }
    out.push_str("\n</details>\n\n");

    let _ = writeln!(
        out,
        "<details><summary>{} switches set by the launcher script at the run's commit (the table above wins; ?: only with some option or PC)</summary>\n",
        run.launcher_defaults.len()
    );
    for (k, v) in &run.launcher_defaults {
        let _ = writeln!(out, "- {k}={v}");
    }
    out.push_str("\n</details>\n\n");

    out.push_str("## Warnings\n\n");
    if run.warnings.is_empty() {
        out.push_str("_none_\n\n");
    } else {
        out.push_str("| kind | whole run | warm part |\n|---|---:|---:|\n");
        for (k, a, b) in &run.warnings {
            let _ = writeln!(out, "| {} | {a} | {b} |", cell(k));
        }
        out.push('\n');
    }

    out.push_str("## Other periodic fields\n\n");
    grouped(&mut out, run, Section::Other, all);
    out
}

fn stat_json(s: &Stat) -> Value {
    let mut o = vec![
        ("n".into(), Value::Num(s.n as f64)),
        ("median".into(), Value::Num(s.median)),
        ("p10".into(), Value::Num(s.p10)),
        ("p90".into(), Value::Num(s.p90)),
        ("first".into(), Value::Num(s.first)),
        ("last".into(), Value::Num(s.last)),
    ];
    if let Some(r) = s.rate {
        o.push(("per_s".into(), Value::Num(r)));
    }
    Value::Obj(o)
}

fn str_map(m: &BTreeMap<String, String>) -> Value {
    Value::Obj(
        m.iter()
            .map(|(k, v)| (k.clone(), Value::Str(v.clone())))
            .collect(),
    )
}

fn pipes_json(p: &[Pipe]) -> Value {
    Value::Arr(
        p.iter()
            .take(20)
            .map(|p| {
                Value::Obj(vec![
                    ("name".into(), Value::Str(p.name.clone())),
                    ("ms_per_frame".into(), Value::Num(p.ms)),
                    ("share_pct".into(), Value::Num(p.share)),
                    ("runs_per_frame".into(), Value::Num(p.runs)),
                    ("blocks_seen".into(), Value::Num(p.seen as f64)),
                ])
            })
            .collect(),
    )
}

pub fn report_json(run: &Run) -> Value {
    let s = |v: &str| Value::Str(v.to_string());
    Value::Obj(vec![
        ("id".into(), s(&run.id)),
        ("tag".into(), s(&run.tag)),
        ("started".into(), s(&run.started)),
        ("commit".into(), s(&run.commit)),
        ("build_commit".into(), s(&run.build_commit)),
        ("note".into(), s(&run.note)),
        ("ended_by".into(), s(&run.ended_by)),
        ("from_secs".into(), Value::Num(run.from_secs)),
        ("log_secs".into(), Value::Num(run.log_secs)),
        ("warm_secs".into(), Value::Num(run.warm_secs)),
        (
            "notes".into(),
            Value::Arr(run.notes.iter().map(|n| s(n)).collect()),
        ),
        (
            "metrics".into(),
            Value::Arr(
                run.metrics
                    .iter()
                    .map(|m| {
                        Value::Obj(vec![
                            ("section".into(), s(m.section.title())),
                            ("group".into(), s(&m.group)),
                            ("name".into(), s(&m.name)),
                            ("stat".into(), stat_json(&m.stat)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "card_ms".into(),
            run.card_ms.as_ref().map_or(Value::Null, stat_json),
        ),
        (
            "profile_blocks".into(),
            Value::Num(run.profile_blocks as f64),
        ),
        ("pipelines".into(), pipes_json(&run.pipelines)),
        ("families".into(), pipes_json(&run.families)),
        ("settings".into(), str_map(&run.settings)),
        ("launcher_defaults".into(), str_map(&run.launcher_defaults)),
        ("log_switches".into(), str_map(&run.log_switches)),
        (
            "warnings".into(),
            Value::Arr(
                run.warnings
                    .iter()
                    .map(|(k, a, b)| {
                        Value::Obj(vec![
                            ("kind".into(), s(k)),
                            ("total".into(), Value::Num(*a as f64)),
                            ("warm".into(), Value::Num(*b as f64)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

// ---------------------------------------------------------------- diff

/// Every comparable number of a run, by section title and key.
pub fn flatten(run: &Run) -> Vec<(&'static str, String, f64)> {
    let mut v = Vec::new();
    for m in &run.metrics {
        let name = if m.stat.rate.is_some() {
            format!("{} (per s)", m.key())
        } else {
            m.key()
        };
        v.push((m.section.title(), name, m.stat.headline()));
    }
    let gpu = Section::Gpu.title();
    if let Some(c) = &run.card_ms {
        v.push((gpu, "card time ms/frame".into(), c.median));
    }
    for p in &run.pipelines {
        v.push((gpu, format!("pipeline: {}", p.name), p.ms));
    }
    for p in &run.families {
        v.push((gpu, format!("family: {}", p.name), p.ms));
    }
    for (k, a, _) in &run.warnings {
        v.push(("Warnings (whole run)", k.clone(), *a as f64));
    }
    v
}

pub const KEY_METRICS: &[&str] = &[
    "fps (captions)",
    "frame ms (captions)",
    "fps (frame line)",
    "frame ms (frame line)",
    "host · frame line › preparing ms",
    "host · frame line › copies ms",
    "host · frame line › copies MB",
    "host · frame line › textures ms",
    "host · frame line › textures MB",
    "host · frame line › GPU wait ms (on the GPU)",
    "host · frame line › copy-back ms",
    "host · frame line › copy-back MB",
    "card time ms/frame",
];

pub struct Commits {
    pub a: String,
    pub b: String,
    pub resolved: bool,
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
    pub log: Vec<String>,
    pub files: Vec<String>,
}

pub struct DiffRow {
    pub key: String,
    pub a: f64,
    pub b: f64,
}

pub struct Diff {
    /// Title, rows in both runs, fields only in A, fields only in B.
    pub sections: Vec<(&'static str, Vec<DiffRow>, Only, Only)>,
    pub key_rows: Vec<DiffRow>,
    /// The CPU section's millisecond fields alone: counters would bury them.
    pub time_rows: Vec<DiffRow>,
    pub launcher_defaults: SettingsDiff,
    pub settings: SettingsDiff,
    pub log_switches: SettingsDiff,
}

type Only = Vec<(String, f64)>;

/// Is this CPU field a time in ms (not a counter, size or pacing figure)?
fn is_time(key: &str) -> bool {
    let (group, name) = key.rsplit_once(" › ").unwrap_or(("", key));
    let pacing = ["present pace", "evenness", "frame times"];
    if key.ends_with("(per s)") || pacing.iter().any(|p| group.contains(p)) {
        return false;
    }
    // These lines give the unit once and leave it out after.
    let all_ms = ["submitting thread's turn", "by what settled"];
    all_ms.iter().any(|g| group.contains(g))
        || name.contains("_ ms")
        || name.contains(" kernel ms")
        || (!name.contains('_') && name.ends_with(" ms"))
        || name.ends_with("ms (on the GPU)")
        || matches!(name, "preparing _" | "waiting for the card _")
        || name.starts_with("in the title's present calls")
        || name.starts_with("in its submit calls")
}

#[derive(Default)]
pub struct SettingsDiff {
    pub only_a: Vec<(String, String)>,
    pub only_b: Vec<(String, String)>,
    pub different: Vec<(String, String, String)>,
}

pub fn settings_diff(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> SettingsDiff {
    let mut d = SettingsDiff::default();
    for (k, va) in a {
        match b.get(k) {
            None => d.only_a.push((k.clone(), va.clone())),
            Some(vb) if vb != va => d.different.push((k.clone(), va.clone(), vb.clone())),
            _ => {}
        }
    }
    for (k, vb) in b {
        if !a.contains_key(k) {
            d.only_b.push((k.clone(), vb.clone()));
        }
    }
    d
}

pub fn diff(a: &Run, b: &Run) -> Diff {
    let fa = flatten(a);
    let fb = flatten(b);
    let mut titles: Vec<&'static str> = Vec::new();
    for (t, _, _) in fa.iter().chain(&fb) {
        if !titles.contains(t) {
            titles.push(*t);
        }
    }
    let order = [
        Section::Frame,
        Section::Cpu,
        Section::Gpu,
        Section::Rt,
        Section::Memory,
    ]
    .map(Section::title);
    titles.sort_by_key(|t| {
        order
            .iter()
            .position(|o| o == t)
            .unwrap_or(order.len() + usize::from(*t == Section::Other.title()))
    });
    let mut sections = Vec::new();
    let mut key_rows = Vec::new();
    let mut time_rows = Vec::new();
    for t in titles {
        let ma: BTreeMap<&str, f64> = fa
            .iter()
            .filter(|r| r.0 == t)
            .map(|r| (r.1.as_str(), r.2))
            .collect();
        let mb: BTreeMap<&str, f64> = fb
            .iter()
            .filter(|r| r.0 == t)
            .map(|r| (r.1.as_str(), r.2))
            .collect();
        let keys: BTreeSet<&str> = ma.keys().chain(mb.keys()).copied().collect();
        let mut rows = Vec::new();
        let (mut only_a, mut only_b) = (Vec::new(), Vec::new());
        for k in keys {
            match (ma.get(k), mb.get(k)) {
                (Some(&x), Some(&y)) => rows.push(DiffRow {
                    key: k.to_string(),
                    a: x,
                    b: y,
                }),
                (Some(_), None) => only_a.push((k.to_string(), ma[k])),
                (None, Some(_)) => only_b.push((k.to_string(), mb[k])),
                (None, None) => {}
            }
        }
        rows.sort_by(|p, q| {
            let d = |r: &DiffRow| {
                if (r.b - r.a).is_finite() {
                    (r.b - r.a).abs()
                } else {
                    -1.0
                }
            };
            d(q).total_cmp(&d(p)).then_with(|| p.key.cmp(&q.key))
        });
        for r in &rows {
            if KEY_METRICS.contains(&r.key.as_str()) {
                key_rows.push(DiffRow {
                    key: r.key.clone(),
                    a: r.a,
                    b: r.b,
                });
            }
        }
        if t == Section::Cpu.title() {
            for r in rows.iter().filter(|r| is_time(&r.key)) {
                time_rows.push(DiffRow {
                    key: r.key.clone(),
                    a: r.a,
                    b: r.b,
                });
            }
        }
        sections.push((t, rows, only_a, only_b));
    }
    key_rows.sort_by_key(|r| KEY_METRICS.iter().position(|k| *k == r.key));
    Diff {
        sections,
        key_rows,
        time_rows,
        launcher_defaults: settings_diff(&a.launcher_defaults, &b.launcher_defaults),
        settings: settings_diff(&a.settings, &b.settings),
        log_switches: settings_diff(&a.log_switches, &b.log_switches),
    }
}

fn rows_table(out: &mut String, rows: &[DiffRow], limit: usize) {
    out.push_str("| metric | A | B | Δ | Δ% |\n|---|---:|---:|---:|---:|\n");
    for r in rows.iter().take(limit) {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
            cell(&r.key),
            num(r.a),
            num(r.b),
            signed(r.b - r.a),
            pct_change(r.a, r.b)
        );
    }
    if rows.len() > limit {
        let _ = writeln!(
            out,
            "\n_{} more rows with smaller changes (--all shows them)_",
            rows.len() - limit
        );
    }
    out.push('\n');
}

fn settings_md(out: &mut String, d: &SettingsDiff) {
    if d.only_a.is_empty() && d.only_b.is_empty() && d.different.is_empty() {
        out.push_str("_the same_\n\n");
        return;
    }
    if !d.different.is_empty() {
        out.push_str("Different values:\n\n| switch | A | B |\n|---|---|---|\n");
        for (k, a, b) in &d.different {
            let _ = writeln!(out, "| {} | `{}` | `{}` |", cell(k), cell(a), cell(b));
        }
        out.push('\n');
    }
    for (title, list) in [("Only in A", &d.only_a), ("Only in B", &d.only_b)] {
        if !list.is_empty() {
            let _ = writeln!(
                out,
                "{title}: {}\n",
                list.iter()
                    .map(|(k, v)| format!("`{k}={v}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
}

pub fn diff_md(a: &Run, b: &Run, d: &Diff, commits: &Commits, all: bool) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# perf-diff: {} → {}\n", a.tag, b.tag);
    let _ = writeln!(out, "- **A** `{}`: {}", a.id, header(a));
    let _ = writeln!(out, "- **B** `{}`: {}\n", b.id, header(b));
    for (who, r) in [("A", a), ("B", b)] {
        if !r.note.is_empty() {
            let _ = writeln!(out, "{who} note: {}  ", r.note);
        }
        for n in &r.notes {
            let _ = writeln!(out, "> {who}: {n}");
        }
    }
    out.push_str("\n## Key metrics\n\n");
    rows_table(&mut out, &d.key_rows, usize::MAX);

    out.push_str("## CPU times that changed (ms per frame)\n\n");
    rows_table(&mut out, &d.time_rows, if all { usize::MAX } else { 30 });

    let log_of = |r: &Run| r.settings.get("DILIH_LOG").cloned().unwrap_or_default();
    if log_of(a) != log_of(b) {
        out.push_str("> The runs logged at different levels (DILIH_LOG): a field or switch found in one run only may just not have been logged in the other. Compare launcher and env settings instead.\n\n");
    }
    out.push_str("## Switch settings (meta.json env, launcher, its arguments)\n\n");
    settings_md(&mut out, &d.settings);
    out.push_str(
        "### Launcher script defaults at each run's commit (env above wins; ?: only with some option or PC)\n\n",
    );
    if a.launcher_defaults.is_empty() || b.launcher_defaults.is_empty() {
        out.push_str("_the script of one of the runs is not in this repository_\n\n");
    } else {
        settings_md(&mut out, &d.launcher_defaults);
    }
    out.push_str("### Switch values the logs print\n\n");
    settings_md(&mut out, &d.log_switches);

    out.push_str("## Commits\n\n");
    if commits.resolved {
        let _ = writeln!(
            out,
            "`{}`..`{}`: {} commits in B not in A, {} in A not in B.\n",
            commits.a,
            commits.b,
            commits.ahead.map_or("?".into(), |n| n.to_string()),
            commits.behind.map_or("?".into(), |n| n.to_string())
        );
        if !commits.log.is_empty() {
            out.push_str("```\n");
            for l in commits.log.iter().take(if all { usize::MAX } else { 30 }) {
                let _ = writeln!(out, "{l}");
            }
            if !all && commits.log.len() > 30 {
                let _ = writeln!(out, "... {} more", commits.log.len() - 30);
            }
            out.push_str("```\n\n");
        }
        let _ = writeln!(
            out,
            "Files touched under crates/ ({}, most changed lines first):\n",
            commits.files.len()
        );
        for f in commits.files.iter().take(if all { usize::MAX } else { 60 }) {
            let _ = writeln!(out, "- {f}");
        }
        if !all && commits.files.len() > 60 {
            let _ = writeln!(out, "- ... {} more", commits.files.len() - 60);
        }
        out.push('\n');
    } else {
        let _ = writeln!(
            out,
            "_`{}` or `{}` is not in this repository; no commit log._\n",
            commits.a, commits.b
        );
    }

    for (title, rows, only_a, only_b) in &d.sections {
        let _ = writeln!(out, "## {title}: by size of change\n");
        if rows.is_empty() {
            out.push_str("_nothing in both runs_\n\n");
        } else {
            rows_table(&mut out, rows, if all { usize::MAX } else { 40 });
        }
        for (who, list) in [("A", only_a), ("B", only_b)] {
            if list.is_empty() {
                continue;
            }
            if all {
                let _ = writeln!(
                    out,
                    "Only in {who}: {}\n",
                    list.iter()
                        .map(|(k, v)| format!("`{k}` = {}", num(*v)))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            } else {
                let _ = writeln!(out, "_{} fields only in {who}_\n", list.len());
            }
        }
    }
    out
}

fn rows_json(rows: &[DiffRow]) -> Value {
    Value::Arr(
        rows.iter()
            .map(|r| {
                Value::Obj(vec![
                    ("key".into(), Value::Str(r.key.clone())),
                    ("a".into(), Value::Num(r.a)),
                    ("b".into(), Value::Num(r.b)),
                    ("delta".into(), Value::Num(r.b - r.a)),
                ])
            })
            .collect(),
    )
}

fn settings_json(d: &SettingsDiff) -> Value {
    let pairs = |l: &[(String, String)]| {
        Value::Obj(
            l.iter()
                .map(|(k, v)| (k.clone(), Value::Str(v.clone())))
                .collect(),
        )
    };
    Value::Obj(vec![
        ("only_a".into(), pairs(&d.only_a)),
        ("only_b".into(), pairs(&d.only_b)),
        (
            "different".into(),
            Value::Obj(
                d.different
                    .iter()
                    .map(|(k, a, b)| {
                        (
                            k.clone(),
                            Value::Arr(vec![Value::Str(a.clone()), Value::Str(b.clone())]),
                        )
                    })
                    .collect(),
            ),
        ),
    ])
}

pub fn diff_json(a: &Run, b: &Run, d: &Diff, c: &Commits) -> Value {
    let only = |l: &Only| Value::Obj(l.iter().map(|(k, v)| (k.clone(), Value::Num(*v))).collect());
    let strs = |l: &[String]| Value::Arr(l.iter().map(|s| Value::Str(s.clone())).collect());
    Value::Obj(vec![
        ("a".into(), Value::Str(a.id.clone())),
        ("b".into(), Value::Str(b.id.clone())),
        ("key_metrics".into(), rows_json(&d.key_rows)),
        ("cpu_times_ms".into(), rows_json(&d.time_rows)),
        ("settings".into(), settings_json(&d.settings)),
        (
            "launcher_defaults".into(),
            settings_json(&d.launcher_defaults),
        ),
        ("log_switches".into(), settings_json(&d.log_switches)),
        (
            "commits".into(),
            Value::Obj(vec![
                ("a".into(), Value::Str(c.a.clone())),
                ("b".into(), Value::Str(c.b.clone())),
                (
                    "in_b_not_a".into(),
                    c.ahead.map_or(Value::Null, |n| Value::Num(n as f64)),
                ),
                (
                    "in_a_not_b".into(),
                    c.behind.map_or(Value::Null, |n| Value::Num(n as f64)),
                ),
                ("log".into(), strs(&c.log)),
                ("files_under_crates".into(), strs(&c.files)),
            ]),
        ),
        (
            "sections".into(),
            Value::Arr(
                d.sections
                    .iter()
                    .map(|(t, rows, oa, ob)| {
                        Value::Obj(vec![
                            ("title".into(), Value::Str(t.to_string())),
                            ("rows".into(), rows_json(rows)),
                            ("only_a".into(), only(oa)),
                            ("only_b".into(), only(ob)),
                        ])
                    })
                    .collect(),
            ),
        ),
    ])
}

// ---------------------------------------------------------------- trend

pub struct TrendRow {
    pub time: String,
    pub tag: String,
    pub commit: String,
    pub fps: Option<f64>,
    pub prep: Option<f64>,
    pub gpu: Option<(f64, &'static str)>,
    pub ended: String,
}

pub fn trend_row(run: &Run) -> TrendRow {
    let frame = |n: &str| {
        run.metrics
            .iter()
            .find(|m| m.section == Section::Frame && m.name == n)
            .map(|m| m.stat.median)
    };
    let gpu = run.card_ms.as_ref().map(|c| (c.median, "ms")).or_else(|| {
        run.find("the card's clock", "the card about _% busy by this count")
            .map(|s| (s.median, "% busy"))
    });
    TrendRow {
        time: run.started.clone(),
        tag: run.tag.clone(),
        commit: if run.build_commit.is_empty() {
            run.commit.clone()
        } else {
            run.build_commit.clone()
        },
        fps: frame("fps (captions)").or_else(|| frame("fps (frame line)")),
        prep: run.metric(FRAME_LINE, "preparing ms").map(|s| s.median),
        gpu,
        ended: if run.short {
            format!("SHORT RUN, not warm; {}", run.ended_by)
        } else {
            run.ended_by.clone()
        },
    }
}

pub fn trend_md(rows: &[TrendRow], from: f64) -> String {
    let mut out = format!(
        "# perf-trend ({} runs, medians from {from:.0} s)\n\nGPU busy: card ms/frame from the pipeline profile, else the card's-clock busy share.\n\n| time | tag | commit | fps | CPU prep ms | GPU busy | ended |\n|---|---|---|---:|---:|---:|---|\n",
        rows.len()
    );
    let o = |v: Option<f64>| v.map(num).unwrap_or_else(|| "-".into());
    for r in rows {
        let gpu = r
            .gpu
            .map(|(v, u)| format!("{} {u}", num(v)))
            .unwrap_or_else(|| "-".into());
        let _ = writeln!(
            out,
            "| {} | {} | `{}` | {} | {} | {} | {} |",
            r.time,
            cell(&r.tag),
            r.commit,
            o(r.fps),
            o(r.prep),
            gpu,
            cell(&r.ended)
        );
    }
    out
}

pub fn trend_json(rows: &[TrendRow]) -> String {
    let o = |v: Option<f64>| {
        v.map_or("null".into(), |v| {
            if v.is_finite() {
                format!("{v}")
            } else {
                "null".into()
            }
        })
    };
    let items: Vec<String> = rows
        .iter()
        .map(|r| {
            format!(
                "{{\"time\":{},\"tag\":{},\"commit\":{},\"fps\":{},\"cpu_prep_ms\":{},\"gpu\":{},\"gpu_unit\":{},\"ended\":{}}}",
                quote(&r.time),
                quote(&r.tag),
                quote(&r.commit),
                o(r.fps),
                o(r.prep),
                o(r.gpu.map(|g| g.0)),
                r.gpu.map_or("null".into(), |g| quote(g.1)),
                quote(&r.ended)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

#[cfg(test)]
mod tests {
    use super::super::run::{load, tests::fake_run};
    use super::*;

    #[test]
    fn numbers_format_compactly() {
        assert_eq!(num(22.34), "22.3");
        assert_eq!(num(1234.6), "1235");
        assert_eq!(num(0.123), "0.12");
        assert_eq!(num(0.0), "0");
        assert_eq!(num(f64::NAN), "-");
        assert_eq!(signed(8.6), "+8.60");
        assert_eq!(pct_change(22.3, 30.9), "+39%");
    }

    #[test]
    fn report_and_diff_of_synthetic_runs() {
        let a = load(&fake_run("da", [20.0, 22.0, 24.0], 25.0, ""), 120.0).unwrap();
        let b = load(
            &fake_run(
                "db",
                [30.0, 31.0, 32.0],
                20.0,
                r#", "ARTIX_PSO_PROF": "1""#,
            ),
            120.0,
        )
        .unwrap();
        let md = report_md(&a, false);
        assert!(md.contains("| preparing ms | 22.0 |"), "{md}");
        assert!(md.contains("Total card time: **30.0 ms/frame**"));
        assert!(md.contains("compute CS_Big_1234abcd"));
        assert!(md.contains("| DILIH_FRAME_LOG | `1` |"));
        let j = report_json(&a).to_json();
        assert!(super::super::json::parse(&j).is_some());

        let d = diff(&a, &b);
        let prep = d
            .key_rows
            .iter()
            .find(|r| r.key == "host · frame line › preparing ms")
            .unwrap();
        assert_eq!((prep.a, prep.b), (22.0, 31.0));
        assert_eq!(
            d.settings.only_b,
            vec![("DILIH_PSO_PROF".to_string(), "1".to_string())]
        );
        let commits = Commits {
            a: "x".into(),
            b: "y".into(),
            resolved: false,
            ahead: None,
            behind: None,
            log: vec![],
            files: vec![],
        };
        let md = diff_md(&a, &b, &d, &commits, false);
        assert!(
            md.contains("| host · frame line › preparing ms | 22.0 | 31.0 | +9.00 | +41% |"),
            "{md}"
        );
        assert!(md.contains("Only in B: `DILIH_PSO_PROF=1`"));
        assert!(d.time_rows.iter().any(|r| r.key.ends_with("preparing ms")));
        assert!(
            d.time_rows
                .iter()
                .any(|r| r.key.ends_with("_ in the lists' steps"))
        );
        assert!(!d.time_rows.iter().any(|r| r.key.contains("draws")));
        assert!(!is_time(
            "host · frame line › write faults taken _ taking # ms"
        ));
        assert!(is_time(
            "host · frame line › write faults taken # taking _ ms"
        ));
        // CPU rows are sorted by the size of their change
        let cpu = &d
            .sections
            .iter()
            .find(|s| s.0 == Section::Cpu.title())
            .unwrap()
            .1;
        assert!(
            cpu.windows(2)
                .all(|w| (w[0].b - w[0].a).abs() >= (w[1].b - w[1].a).abs())
        );
        assert!(super::super::json::parse(&diff_json(&a, &b, &d, &commits).to_json()).is_some());

        let rows = [trend_row(&a), trend_row(&b)];
        let t = trend_md(&rows, 120.0);
        assert!(t.contains("| 25.0 | 22.0 | 30.0 ms |"), "{t}");
        assert!(super::super::json::parse(&trend_json(&rows)).is_some());
        for r in [&a, &b] {
            let _ = std::fs::remove_dir_all(&r.dir);
        }
    }
}
