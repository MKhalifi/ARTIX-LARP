//! Text-level parsing of a harness run: the tracing log (stderr.txt) and the
//! window captions (shots.log). Nothing here knows which metrics matter; it
//! turns prose lines into (label, number) pairs that stay stable across runs.

use std::borrow::Cow;

/// Removes ANSI escape sequences (colours, OSC titles) from a line.
pub fn strip_ansi(s: &str) -> Cow<'_, str> {
    if !s.contains('\u{1b}') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match it.peek() {
            Some('[') => {
                it.next();
                // CSI: parameters, then one final byte in @..~
                for c in it.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                it.next();
                // OSC: up to BEL or ESC \
                while let Some(c) = it.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' {
                        it.next();
                        break;
                    }
                }
            }
            Some(_) => {
                it.next();
            }
            None => {}
        }
    }
    Cow::Owned(out)
}

/// One tracing line: `2026-12-03T05:10:05.467247Z  INFO dilih_gpu::host: message`.
#[derive(Debug, Clone, PartialEq)]
pub struct LogLine<'a> {
    /// Seconds since the Unix epoch.
    pub t: f64,
    pub level: &'a str,
    pub target: &'a str,
    pub msg: &'a str,
}

pub fn parse_log_line(line: &str) -> Option<LogLine<'_>> {
    let line = line.trim_end();
    let (ts, rest) = line.split_once(char::is_whitespace)?;
    let t = timestamp(ts)?;
    let rest = rest.trim_start();
    let (level, rest) = rest.split_once(char::is_whitespace)?;
    if !matches!(level, "TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR") {
        return None;
    }
    let rest = rest.trim_start();
    let colon = rest
        .find(": ")
        .or_else(|| rest.strip_suffix(':').map(|r| r.len()))?;
    let target = &rest[..colon];
    let msg = rest.get(colon + 2..).unwrap_or("");
    Some(LogLine {
        t,
        level,
        target,
        msg,
    })
}

/// `YYYY-MM-DDTHH:MM:SS[.frac]Z` as seconds since the Unix epoch.
pub fn timestamp(s: &str) -> Option<f64> {
    let s = s.strip_suffix('Z').unwrap_or(s);
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split(':');
    let (hh, mm) = (
        t.next()?.parse::<f64>().ok()?,
        t.next()?.parse::<f64>().ok()?,
    );
    let ss = t.next()?.parse::<f64>().ok()?;
    Some(days_from_civil(y, m, day) as f64 * 86400.0 + hh * 3600.0 + mm * 60.0 + ss)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `dilih_gpu::host::psoprof` -> `host::psoprof`; the pre-rename
/// `artix_gpu` spelling maps to the same name.
pub fn short_target(t: &str) -> String {
    let t = t
        .strip_prefix("artix_")
        .map(|r| format!("dilih_{r}"))
        .unwrap_or_else(|| t.to_string());
    match t.strip_prefix("dilih_gpu::") {
        Some(r) => r.to_string(),
        None if t == "dilih_gpu" => "gpu".into(),
        None => t,
    }
}

/// Old builds spell every switch ARTIX_*; renamed ones DILIH_*.
pub fn norm_switch_names(s: &str) -> Cow<'_, str> {
    if s.contains("ARTIX_") {
        Cow::Owned(s.replace("ARTIX_", "DILIH_"))
    } else {
        Cow::Borrowed(s)
    }
}

/// Splits a message into its kind (the text before the first `: `, numbers
/// blanked) and the rest. The per-second frame line (`19.5 fps, 51.3
/// ms/frame (...`) is kind `frame line` and keeps its whole text.
pub fn split_kind(msg: &str) -> (String, &str) {
    let m = msg.trim_start();
    if m.starts_with(|c: char| c.is_ascii_digit()) && m.contains(" fps, ") && m.contains("ms/frame")
    {
        return ("frame line".into(), m);
    }
    match m.find(": ").filter(|&i| i <= 160) {
        Some(i) => (template(&m[..i]), &m[i + 2..]),
        None => (template(&m[..m.len().min(60)]), m),
    }
}

/// Blanks every word that holds a digit (numbers, hex ids, hashes) as `#`
/// and squeezes the spaces, so lines of one kind map to one key.
pub fn template(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if word.chars().any(|c| c.is_ascii_digit()) {
            // a trailing sentence dot is not part of the number
            let dot = word.ends_with('.');
            out.push('#');
            if dot {
                out.push('.');
            }
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in s.chars() {
        if c.is_alphanumeric() || c == '_' || c == '.' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            if c.is_whitespace() {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            } else {
                out.push(c);
            }
        }
    }
    flush(&mut word, &mut out);
    out.trim().to_string()
}

/// Numbers that stand alone as words: `13.0`, `78%`, `NaN`; not `p95`,
/// `0x1f`, `1.02x`, `2^27`, or `DILIH_X=1` (a switch's value, not a measure).
pub fn number_spans(s: &str) -> Vec<(usize, usize, f64)> {
    let b = s.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let prev = if i == 0 { b' ' } else { b[i - 1] };
        let starts_number =
            b[i].is_ascii_digit() || (b[i] == b'-' && b.get(i + 1).is_some_and(u8::is_ascii_digit));
        if starts_number && !word(prev) && !matches!(prev, b'=' | b'^' | b'.' | b'#' | b'-') {
            let start = i;
            i += 1;
            while i < b.len()
                && (b[i].is_ascii_digit()
                    || (b[i] == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)))
            {
                i += 1;
            }
            let next = b.get(i).copied().unwrap_or(b' ');
            let plain_end = !word(next) && !matches!(next, b'^' | b'=' | b'.');
            let sentence_end = next == b'.' && !b.get(i + 1).is_some_and(u8::is_ascii_alphanumeric);
            if (plain_end || sentence_end)
                && let Ok(v) = s[start..i].parse::<f64>()
            {
                out.push((start, i, v));
            }
            while i < b.len() && word(b[i]) {
                i += 1;
            }
            continue;
        }
        if b[i..].starts_with(b"NaN") && !word(prev) && !b.get(i + 3).copied().is_some_and(word) {
            out.push((i, i + 3, f64::NAN));
            i += 3;
            continue;
        }
        if word(b[i]) {
            while i < b.len() && word(b[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// The numeric fields of a prose line. The text is cut at `; , ( ) : | [ ]`
/// and each number in a piece is named by the piece with that number shown
/// as `_` and the piece's other numbers as `#`:
/// `copies 13.0 ms 27.4 MB` -> `copies _ ms # MB` = 13.0, `copies # ms _ MB` = 27.4.
/// Pieces with more than four numbers (frame-time lists) are skipped. A piece
/// that says nothing but a unit (`6638 MB`), or repeats a label, is named with
/// the piece before it, so its name does not depend on its place in the line.
pub fn numeric_fields(rest: &str) -> Vec<(String, f64)> {
    let mut out: Vec<(String, f64)> = Vec::new();
    let mut before = String::new();
    for seg in rest.split([';', ',', '(', ')', ':', '|', '[', ']']) {
        let context = before.clone();
        if seg.chars().any(char::is_alphabetic) {
            before = template(seg);
        }
        let spans = number_spans(seg);
        if spans.is_empty() || spans.len() > 4 {
            continue;
        }
        let mut words_only = seg.to_string();
        for &(a, b, _) in spans.iter().rev() {
            words_only.replace_range(a..b, "");
        }
        if !words_only.chars().any(char::is_alphabetic) {
            continue;
        }
        for (k, &(_, _, v)) in spans.iter().enumerate() {
            let mut label = String::new();
            let mut last = 0;
            for (j, &(a, b, _)) in spans.iter().enumerate() {
                label.push_str(&seg[last..a]);
                label.push(if j == k { '_' } else { '#' });
                last = b;
            }
            label.push_str(&seg[last..]);
            let mut label = label.split_whitespace().collect::<Vec<_>>().join(" ");
            let bare = !words_only
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| w.len() > 2 && !matches!(w, "KiB" | "MiB" | "GiB"));
            if !context.is_empty() && (bare || out.iter().any(|(l, _)| *l == label)) {
                label = format!("{context}: {label}");
            }
            clip(&mut label, 130);
            let base = label.clone();
            let mut n = 2;
            while out.iter().any(|(l, _)| *l == label) {
                label = format!("{base} ({n})");
                n += 1;
            }
            out.push((label, v));
        }
    }
    out
}

fn clip(s: &mut String, max: usize) {
    if s.len() > max {
        let cut = (0..=max).rev().find(|&i| s.is_char_boundary(i));
        s.truncate(cut.unwrap_or(0));
        s.push('…');
    }
}

/// The switches a launcher script sets: `    DILIH_X = '1'` in its table, and
/// `$set.DILIH_X = '1'` or deeper-indented entries, which depend on its
/// options or the PC and get a trailing `?`.
pub fn launcher_switches(script: &str) -> Vec<(String, String)> {
    let script = norm_switch_names(script);
    let mut out: Vec<(String, String)> = Vec::new();
    for line in script.lines() {
        let body = line.trim_start();
        let indent = line.len() - body.len();
        let (body, always) = match body.find("$set.DILIH_") {
            Some(i) if !body.starts_with('#') => (&body[i + 5..], false),
            _ => (body, indent <= 4),
        };
        if !body.starts_with("DILIH_") {
            continue;
        }
        let Some((name, value)) = body.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = value.trim_start();
        let value = match value.strip_prefix('\'') {
            Some(v) => v.split('\'').next().unwrap_or(""),
            None => {
                let v = value.split(" #").next().unwrap_or("").trim_end();
                // `if (...) { $set.DILIH_X = $y }`: the brace closes the if
                v.strip_suffix(" }")
                    .filter(|v| !v.contains('{'))
                    .unwrap_or(v)
            }
        };
        let value = format!("{value}{}", if always { "" } else { "?" });
        match out.iter_mut().find(|(n, _)| n == name) {
            Some((_, v)) if v.split(", ").any(|x| x == value) => {}
            Some((_, v)) => {
                v.push_str(", ");
                v.push_str(&value);
            }
            None => out.push((name.to_string(), value)),
        }
    }
    out
}

/// `key=number` pairs of a structured line (`tlas_builds=1 blas_prep_ms=1222`).
pub fn kv_fields(msg: &str) -> Vec<(String, f64)> {
    msg.split_whitespace()
        .filter_map(|tok| {
            let (k, v) = tok.split_once('=')?;
            let v = v.trim_end_matches([',', ';', ')']);
            if k.is_empty()
                || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                || v.starts_with("0x")
            {
                return None;
            }
            v.parse::<f64>().ok().map(|v| (k.to_string(), v))
        })
        .collect()
}

/// Switch values as the layer prints them: `(DILIH_RELAY=1)`,
/// `DILIH_LOW_VRAM=auto`, `DILIH_ALLOC_AHEAD on`. Some are hints ("=0
/// leaves it out") rather than the value in force.
pub fn switch_mentions(msg: &str) -> Vec<(String, String)> {
    let msg = norm_switch_names(msg);
    let mut out = Vec::new();
    let mut rest: &str = &msg;
    while let Some(i) = rest.find("DILIH_") {
        let tail = &rest[i..];
        let name_len = tail
            .find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
            .unwrap_or(tail.len());
        let name = tail[..name_len].trim_end_matches('_');
        let after = &tail[name_len..];
        let value = if let Some(v) = after.strip_prefix('=') {
            let end = v.find([',', ';', ')', ' ', ':', ']']).unwrap_or(v.len());
            Some(v[..end].to_string())
        } else if let Some(v) = after.strip_prefix(' ') {
            let w = v.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("");
            matches!(w, "on" | "off").then(|| w.to_string())
        } else {
            None
        };
        if let Some(v) = value.filter(|v| !v.is_empty() && name.len() > 6) {
            out.push((name.to_string(), v));
        }
        rest = &tail[name_len.max(1)..];
    }
    out
}

/// One window caption from shots.log:
/// `   3.0s ok True 2458 x 1353 mem 7355 ws 4960 free 12344 :: DILIH | Grand Theft Auto VI | 45.7 FPS | 21.9 ms | 3 draws | WARMED UP`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Caption {
    pub t: f64,
    pub fps: Option<f64>,
    pub ms: Option<f64>,
    pub draws: Option<f64>,
    pub mem: Option<f64>,
    pub ws: Option<f64>,
    pub free: Option<f64>,
}

pub fn parse_caption(line: &str) -> Option<Caption> {
    let line = strip_ansi(line);
    let line = line.trim();
    let (t, rest) = line.split_once(char::is_whitespace)?;
    let t = t.strip_suffix('s')?.parse().ok()?;
    let (head, caption) = rest.split_once(" :: ").unwrap_or((rest, ""));
    let mut c = Caption {
        t,
        ..Default::default()
    };
    let toks: Vec<&str> = head.split_whitespace().collect();
    for w in toks.windows(2) {
        let v = w[1].parse().ok();
        match w[0] {
            "mem" => c.mem = v,
            "ws" => c.ws = v,
            "free" => c.free = v,
            _ => {}
        }
    }
    for part in caption.split('|').map(str::trim) {
        let mut it = part.split_whitespace();
        let (Some(v), Some(unit), None) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let Ok(v) = v.parse::<f64>() else { continue };
        match unit {
            "FPS" | "fps" => c.fps = Some(v),
            "ms" => c.ms = Some(v),
            "draws" => c.draws = Some(v),
            _ => {}
        }
    }
    Some(c)
}

/// A warning's kind: target plus message with numbers blanked, cut before the
/// structured `key=value` fields.
pub fn warning_kind(target: &str, msg: &str) -> String {
    let msg = norm_switch_names(msg);
    let mut cut = msg.len();
    for (i, _) in msg.match_indices(' ') {
        let w = &msg[i + 1..];
        let key_len = w
            .find(|c: char| !(c.is_ascii_lowercase() || c == '_'))
            .unwrap_or(w.len());
        if key_len > 0 && w[key_len..].starts_with('=') {
            cut = i;
            break;
        }
    }
    let mut kind = template(&msg[..cut]);
    clip(&mut kind, 120);
    format!("{}: {kind}", short_target(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "\u{1b}[2m2026-12-03T05:20:05.467247Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mdilih_gpu::host\u{1b}[0m\u{1b}[2m:\u{1b}[0m 19.5 fps, 51.3 ms/frame (36.5 preparing: copies 13.0 ms 27.4 MB, textures 2.1 ms 40.9 MB; 0.1 on the GPU; 5.7 copying back 1.1 MB; outside the submission path: the presenting thread on the CPU NaN ms, title fence waits 0.0 taking 0.2 ms from asking to reached), 5991 draws/frame, dropped 342 without a host pipeline (0 being made) and 972 indirect";

    #[test]
    fn strips_ansi_and_parses_the_frame_line() {
        let s = strip_ansi(HOST);
        let l = parse_log_line(&s).unwrap();
        assert_eq!(l.level, "INFO");
        assert_eq!(l.target, "dilih_gpu::host");
        let (kind, rest) = split_kind(l.msg);
        assert_eq!(kind, "frame line");
        let f = numeric_fields(rest);
        let get = |k: &str| f.iter().find(|(l, _)| l == k).map(|(_, v)| *v);
        assert_eq!(get("_ fps"), Some(19.5));
        assert_eq!(get("_ ms/frame"), Some(51.3));
        assert_eq!(get("_ preparing"), Some(36.5));
        assert_eq!(get("copies _ ms # MB"), Some(13.0));
        assert_eq!(get("copies # ms _ MB"), Some(27.4));
        assert_eq!(get("textures _ ms # MB"), Some(2.1));
        assert_eq!(get("_ on the GPU"), Some(0.1));
        assert_eq!(get("_ copying back # MB"), Some(5.7));
        assert_eq!(
            get("title fence waits # taking _ ms from asking to reached"),
            Some(0.2)
        );
        assert_eq!(get("_ draws/frame"), Some(5991.0));
        assert!(
            get("the presenting thread on the CPU _ ms")
                .unwrap()
                .is_nan()
        );
    }

    #[test]
    fn numbers_inside_words_and_switches_are_not_fields() {
        let f = numeric_fields(
            "evenness: median 47.6, p95 58.0, 1.02x, (DILIH_RELAY=1), 2^27, 0x20004 slot, 78% busy",
        );
        let labels: Vec<_> = f.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["median _", "p95 _", "_% busy"]);
    }

    #[test]
    fn kinds_are_stable_across_samples() {
        let (a, _) = split_kind("per frame over the last 1.0 s (21 frames): clamps 0 (0.00 ms)");
        let (b, _) = split_kind("per frame over the last 1.0 s (22 frames): clamps 3 (0.10 ms)");
        assert_eq!(a, b);
        assert_eq!(a, "per frame over the last # s (# frames)");
        assert_eq!(short_target("artix_gpu::host"), "host");
        assert_eq!(short_target("dilih_gpu"), "gpu");
        assert_eq!(norm_switch_names("(ARTIX_RELAY=1)"), "(DILIH_RELAY=1)");
    }

    #[test]
    fn duplicate_labels_get_numbered() {
        let f = numeric_fields("a 1 ms, a 2 ms");
        assert_eq!(
            f,
            vec![
                ("a _ ms".to_string(), 1.0),
                ("a # ms: a _ ms".to_string(), 2.0)
            ]
        );
    }

    #[test]
    fn bare_units_are_named_by_the_piece_before() {
        let f = numeric_fields("textures: 4 uploaded so far (6638 MB), 3 waiting, spare 2 MB");
        let labels: Vec<_> = f.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            labels,
            [
                "_ uploaded so far",
                "# uploaded so far: _ MB",
                "_ waiting",
                "spare _ MB"
            ]
        );
    }

    #[test]
    fn launcher_tables() {
        let s = "$set = [ordered]@{\n    ARTIX_THIN = '1'   # threads\n    DILIH_CAS = $Cas.ToString()\n}\nif ($x) { $set.DILIH_THIN = '0' }\nif ($y) { $set.DILIH_LOW = $Low }\n        DILIH_MEM_PLAN = '1'\n# DILIH_NOPE = '1'\n";
        let want = [
            ("DILIH_THIN", "1, 0?"),
            ("DILIH_CAS", "$Cas.ToString()"),
            ("DILIH_LOW", "$Low?"),
            ("DILIH_MEM_PLAN", "1?"),
        ];
        assert_eq!(
            launcher_switches(s),
            want.map(|(a, b)| (a.to_string(), b.to_string()))
        );
    }

    #[test]
    fn timestamps_cross_midnight() {
        let a = timestamp("2026-12-02T23:59:59.5Z").unwrap();
        let b = timestamp("2026-12-03T00:00:01Z").unwrap();
        assert!((b - a - 1.5).abs() < 1e-6);
        assert_eq!(timestamp("1970-01-01T00:00:00Z"), Some(0.0));
    }

    #[test]
    fn captions() {
        let c = parse_caption("  213.0s ok True 2458 x 1353 mem 7355 ws 4960 free 12344 :: DILIH | Grand Theft Auto VI | 19.5 FPS | 51.2 ms | 6758 draws | WARMED UP").unwrap();
        assert_eq!(
            (c.t, c.fps, c.ms, c.draws, c.mem, c.free),
            (
                213.0,
                Some(19.5),
                Some(51.2),
                Some(6758.0),
                Some(7355.0),
                Some(12344.0)
            )
        );
        let c = parse_caption("  251.6s no window").unwrap();
        assert_eq!(c.fps, None);
        assert!(parse_caption("garbage").is_none());
    }

    #[test]
    fn structured_and_switch_fields() {
        let kv = kv_fields(
            "native RT: built TLAS first_missed_in=\"none\" tlas_builds=1 blas_prep_ms=1222 first_missed_blas=0x0",
        );
        assert_eq!(
            kv,
            vec![("tlas_builds".into(), 1.0), ("blas_prep_ms".into(), 1222.0)]
        );
        let sw = switch_mentions(
            "relay (ARTIX_RELAY=1): x; profile normal (DILIH_LOW_VRAM=auto); (DILIH_ALLOC_AHEAD on, DILIH_UAV_POOL off) DILIH_TWIN_MIRROR)",
        );
        assert_eq!(
            sw,
            vec![
                ("DILIH_RELAY".into(), "1".into()),
                ("DILIH_LOW_VRAM".into(), "auto".into()),
                ("DILIH_ALLOC_AHEAD".into(), "on".into()),
                ("DILIH_UAV_POOL".into(), "off".into())
            ]
        );
    }

    #[test]
    fn warning_kinds_drop_ids() {
        let k = warning_kind(
            "dilih_gpu::device",
            "a pipeline creation method that is not implemented: the title goes without this pipeline slot=0x3c2 calls=4",
        );
        assert_eq!(
            k,
            "device: a pipeline creation method that is not implemented: the title goes without this pipeline"
        );
    }
}
