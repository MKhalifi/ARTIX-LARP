//! Run analysis: `perf-report`, `perf-diff` and `perf-trend` over harness run
//! folders (`<YYYYMMDD-HHMMSS-TAG>/` with stderr.txt, shots.log, meta.json,
//! status.json). See README "Analysing runs".

mod json;
mod parse;
mod render;
mod run;

pub use run::resolve as run_folder;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Md,
    Json,
}

impl Format {
    pub fn pick(md: bool, json: bool) -> Format {
        if json && !md {
            Format::Json
        } else {
            Format::Md
        }
    }
}

pub fn report(dir: &str, from_secs: f64, format: Format, all: bool, repo: &Path) -> Result<()> {
    let mut run = run::load(&run::resolve(dir)?, from_secs)?;
    launcher_defaults(repo, &mut run);
    match format {
        Format::Md => print!("{}", render::report_md(&run, all)),
        Format::Json => println!("{}", render::report_json(&run).to_json()),
    }
    Ok(())
}

pub fn diff(
    a: &str,
    b: &str,
    from_secs: f64,
    format: Format,
    all: bool,
    repo: &Path,
) -> Result<()> {
    let mut ra = run::load(&run::resolve(a)?, from_secs)?;
    let mut rb = run::load(&run::resolve(b)?, from_secs)?;
    launcher_defaults(repo, &mut ra);
    launcher_defaults(repo, &mut rb);
    let d = render::diff(&ra, &rb);
    let commits = commits(repo, &ra, &rb);
    match format {
        Format::Md => print!("{}", render::diff_md(&ra, &rb, &d, &commits, all)),
        Format::Json => println!("{}", render::diff_json(&ra, &rb, &d, &commits).to_json()),
    }
    Ok(())
}

pub fn trend(patterns: &[String], from_secs: f64, format: Format) -> Result<()> {
    let mut dirs = Vec::new();
    for p in patterns {
        dirs.extend(expand(p)?);
    }
    dirs.sort_by_key(|d| d.file_name().map(|n| n.to_os_string()));
    dirs.dedup();
    anyhow::ensure!(!dirs.is_empty(), "no run folders match {patterns:?}");
    let mut rows = Vec::new();
    for d in dirs {
        let run = run::load(&d, from_secs)?;
        rows.push(render::trend_row(&run));
    }
    match format {
        Format::Md => print!("{}", render::trend_md(&rows, from_secs)),
        Format::Json => println!("{}", render::trend_json(&rows)),
    }
    Ok(())
}

/// A run folder has at least one of the harness's files.
fn is_run_dir(p: &Path) -> bool {
    p.is_dir()
        && ["stderr.txt", "meta.json", "shots.log"]
            .iter()
            .any(|f| p.join(f).is_file())
}

/// Glob over the last path component (`runs/*AO1*`, `*RO2*`); a pattern
/// without a folder looks in the harness runs folder. A plain folder of runs
/// lists its runs; anything else goes through the tag lookup.
fn expand(pattern: &str) -> Result<Vec<PathBuf>> {
    let path = PathBuf::from(pattern);
    if !pattern.contains(['*', '?']) {
        if path.is_dir() && !is_run_dir(&path) {
            let mut v: Vec<PathBuf> = fs::read_dir(&path)?
                .flatten()
                .map(|e| e.path())
                .filter(|p| is_run_dir(p))
                .collect();
            v.sort();
            return Ok(v);
        }
        return Ok(vec![run::resolve(pattern)?]);
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(pattern)
        .to_string();
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => run::runs_root(),
    };
    let mut v: Vec<PathBuf> = fs::read_dir(&parent)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.retain(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| glob_match(&name, n))
            && is_run_dir(p)
    });
    v.sort();
    Ok(v)
}

fn glob_match(pat: &str, s: &str) -> bool {
    let (p, s): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The harness took the launcher from its own checkout (meta.json's commit),
/// not from the binary's.
fn launcher_defaults(repo: &Path, run: &mut run::Run) {
    let Some(script) = run.settings.get("meta.launcher") else {
        return;
    };
    let spec = format!("{}:{}", run.commit, script.replace('\\', "/"));
    if let Some(text) = git(repo, &["show", &spec]) {
        run.launcher_defaults = parse::launcher_switches(&text).into_iter().collect();
    }
}

/// `git diff --numstat` lines as `path (+a -d)`, most changed first; files
/// only renamed are left out.
fn by_lines_changed(numstat: &str) -> Vec<String> {
    let mut v: Vec<(u64, String)> = numstat
        .lines()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let (a, d, path) = (f.next()?, f.next()?, f.next()?);
            let n = |s: &str| s.parse::<u64>().unwrap_or(0);
            let total = n(a) + n(d);
            (total > 0 || a == "-").then(|| (total, format!("{path} (+{a} -{d})")))
        })
        .collect();
    v.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| x.1.cmp(&y.1)));
    v.into_iter().map(|(_, s)| s).collect()
}

/// The commit a run's binary came from when the repository knows it (the
/// binary's own banner), else the harness repo's HEAD at launch.
fn pick_commit(repo: &Path, r: &run::Run) -> (String, bool) {
    for c in [&r.build_commit, &r.commit] {
        if !c.is_empty()
            && git(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{c}^{{commit}}"),
                ],
            )
            .is_some()
        {
            return (c.clone(), true);
        }
    }
    let c = if r.build_commit.is_empty() {
        r.commit.clone()
    } else {
        r.build_commit.clone()
    };
    (c, false)
}

fn commits(repo: &Path, a: &run::Run, b: &run::Run) -> render::Commits {
    let (ca, oka) = pick_commit(repo, a);
    let (cb, okb) = pick_commit(repo, b);
    let mut c = render::Commits {
        a: ca.clone(),
        b: cb.clone(),
        resolved: oka && okb,
        ahead: None,
        behind: None,
        log: vec![],
        files: vec![],
    };
    if !c.resolved {
        return c;
    }
    let count =
        |range: String| git(repo, &["rev-list", "--count", &range]).and_then(|s| s.parse().ok());
    c.ahead = count(format!("{ca}..{cb}"));
    c.behind = count(format!("{cb}..{ca}"));
    c.log = git(repo, &["log", "--oneline", &format!("{ca}..{cb}")])
        .map(|s| s.lines().map(String::from).collect())
        .unwrap_or_default();
    c.files = git(
        repo,
        &["diff", "--numstat", "-M", &ca, &cb, "--", "crates/"],
    )
    .map(|s| by_lines_changed(&s))
    .unwrap_or_default();
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_by_size_of_change() {
        let got =
            by_lines_changed("1\t2\tcrates/a.rs\n0\t0\tcrates/{x => y}/b.rs\n9\t9\tcrates/c.rs");
        assert_eq!(got, ["crates/c.rs (+9 -9)", "crates/a.rs (+1 -2)"]);
    }

    #[test]
    fn globs() {
        assert!(glob_match("*AO1*", "20261202-213826-AO15a-everything"));
        assert!(glob_match("2026120?-*", "20261202-104424-RO2"));
        assert!(!glob_match("*AO1*", "20261202-104424-RO2-house"));
        assert!(glob_match("*", ""));
    }

    #[test]
    fn expands_a_folder_glob() {
        let root = std::env::temp_dir().join(format!("perfreport-glob-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for n in [
            "20261202-100000-AO1",
            "20261202-110000-AO2",
            "20261202-120000-RO1",
            "not-a-run",
        ] {
            fs::create_dir_all(root.join(n)).unwrap();
            if n != "not-a-run" {
                fs::write(root.join(n).join("meta.json"), "{}").unwrap();
            }
        }
        let got = expand(&format!("{}/*AO*", root.display())).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(expand(&root.display().to_string()).unwrap().len(), 3);
        let _ = fs::remove_dir_all(&root);
    }
}
