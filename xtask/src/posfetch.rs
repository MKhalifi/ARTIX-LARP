//! `cargo xtask posfetch610 <from> <to>`: the shader model 6.10 variants of the replacement
//! shaders that read the hit triangle's positions from the layer's pool (`.views` lines with
//! `positions`, `shaders/replace/README.md` "Ray tracing"), reading them from the bottom level
//! instead (`RayQuery::CommittedTriangleObjectPositions`, preview). `<from>` and `<to>` are
//! folders of sources (`<ARTIX_SHADERS_DIR>\replace`, `<ARTIX_SHADERS_610_DIR>\replace`); the
//! build compiles `<to>` at `*_6_10` (`apps/artix/build.rs`). Nothing of either is committed
//! (docs/asset-policy.md).
//!
//! The rewrite is of the form those sources have: per query site `rq<n>`, `uint rq<n>_tri =
//! RT_NONE;` (the triangle's pool address), set by `rq<n>_tri = rt_triangle(rt_instances<k>
//! .Load(4u * <query>.CommittedInstanceIndex()), ...);` inside the query's committed-triangle
//! branch, and read by `rt_pool.Load(rq<n>_tri + <bytes>u ...)` / `Load3`: 36 bytes a
//! triangle, three `float3` in index order. Each becomes `float3 rq<n>_p0..p2`, taken at the
//! same place from the query, and the loads their components (`asuint`). `rq<n>_tri` is set to
//! 0 (not `RT_NONE`): the position branch is always taken. Anything else that reads the pool
//! through `rq<n>_tri` fails the rewrite.

use std::path::Path;

use anyhow::{Context, Result, bail};

const HEADER: &str = "// SM 6.10 variant (cargo xtask posfetch610): the committed hit's triangle positions come from \
                      RayQuery::CommittedTriangleObjectPositions, not the layer's pool.\n";

/// The lines above a site within which its committed-triangle test must stand.
const TEST_WITHIN: usize = 16;

fn ident(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `rq1_tri + 12u + 4u` -> (`rq1`, 16).
fn tri_offset(inner: &str) -> Option<(&str, u32)> {
    let mut terms = inner.split('+').map(str::trim);
    let site = terms.next()?.strip_suffix("_tri").filter(|p| ident(p))?;
    let mut bytes = 0;
    for t in terms {
        bytes += t.strip_suffix('u')?.parse::<u32>().ok()?;
    }
    Some((site, bytes))
}

/// One line's `rt_pool.Load(<site>_tri + ...)` and `Load3(...)` as the site's positions.
fn loads(line: &str, n: usize) -> Result<(String, usize)> {
    const LOAD: &str = "rt_pool.Load";
    let (mut out, mut rest, mut count) = (String::new(), line, 0);
    while let Some(i) = rest.find(LOAD) {
        out.push_str(&rest[..i + LOAD.len()]);
        let after = &rest[i + LOAD.len()..];
        let (three, args) = after.strip_prefix('3').map_or((false, after), |a| (true, a));
        let parsed = args.strip_prefix('(').and_then(|a| a.find(')').map(|c| (&a[..c], &a[c + 1..])));
        let Some((site, bytes, tail)) = parsed.and_then(|(inner, tail)| tri_offset(inner).map(|(s, b)| (s, b, tail))) else {
            if args.split(')').next().is_some_and(|a| a.contains("_tri")) {
                bail!("line {n}: a pool read through a site it cannot rewrite: {}", line.trim());
            }
            rest = after;
            continue;
        };
        let (vertex, within) = (bytes / 12, bytes % 12);
        if vertex > 2 || within % 4 != 0 || (three && within != 0) {
            bail!("line {n}: pool read at byte {bytes} of a triangle: {}", line.trim());
        }
        out.truncate(out.len() - LOAD.len());
        if three {
            out.push_str(&format!("asuint({site}_p{vertex})"));
        } else {
            out.push_str(&format!("asuint({site}_p{vertex}.{})", ["x", "y", "z"][(within / 4) as usize]));
        }
        count += 1;
        rest = tail;
    }
    out.push_str(rest);
    Ok((out, count))
}

/// The 6.10 variant of a source, with its sites and pool reads rewritten.
pub fn rewrite(source: &str) -> Result<(String, usize, usize)> {
    let lines: Vec<&str> = source.lines().collect();
    let (mut out, mut sites, mut reads) = (String::from(HEADER), 0, 0);
    for (i, line) in lines.iter().enumerate() {
        let body = line.trim_start();
        let indent = &line[..line.len() - body.len()];
        if let Some(site) = body.strip_prefix("uint ").and_then(|r| r.strip_suffix("_tri = RT_NONE;")).filter(|s| ident(s)) {
            let zero = "float3(0.0f, 0.0f, 0.0f)";
            out.push_str(&format!("{line}\n{indent}float3 {site}_p0 = {zero}, {site}_p1 = {zero}, {site}_p2 = {zero};\n"));
            continue;
        }
        if let Some((site, args)) = body.split_once("_tri = rt_triangle(").filter(|(s, _)| ident(s)) {
            let query = args
                .split_once("4u * ")
                .and_then(|(_, r)| r.split_once(".CommittedInstanceIndex()"))
                .map(|(q, _)| q)
                .filter(|q| ident(q))
                .with_context(|| format!("line {}: a site whose query is not named: {body}", i + 1))?;
            let test = format!("{query}.CommittedStatus() == COMMITTED_TRIANGLE_HIT");
            if !lines[i.saturating_sub(TEST_WITHIN)..i].iter().any(|l| l.contains(&test)) {
                bail!("line {}: no `{test}` in the {TEST_WITHIN} lines above the site", i + 1);
            }
            out.push_str(&format!(
                "{indent}{site}_tri = 0u; {{ BuiltInTrianglePositions rt_p = {query}.CommittedTriangleObjectPositions(); \
                 {site}_p0 = rt_p.p0; {site}_p1 = rt_p.p1; {site}_p2 = rt_p.p2; }}\n"
            ));
            sites += 1;
            continue;
        }
        let (line, n) = loads(line, i + 1)?;
        reads += n;
        out.push_str(&line);
        out.push('\n');
    }
    Ok((out, sites, reads))
}

/// Whether a `.views` declares a view with `positions`.
fn declares_positions(views: &str) -> bool {
    views.lines().filter(|l| !l.trim_start().starts_with('#')).any(|l| l.split_whitespace().nth(3) == Some("positions"))
}

pub fn run(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| to.display().to_string())?;
    let mut made = 0;
    let mut paths: Vec<_> = std::fs::read_dir(from)
        .with_context(|| from.display().to_string())?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<_>>()?;
    paths.sort();
    for path in &paths {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        // (includes beside them, as the sources find them)
        if name.ends_with(".hlsli") {
            std::fs::copy(path, to.join(name))?;
            continue;
        }
        let Some(stem) = name.strip_suffix(".views") else { continue };
        let views = std::fs::read_to_string(path)?;
        if !declares_positions(&views) {
            continue;
        }
        let hlsl = from.join(format!("{stem}.hlsl"));
        let source = std::fs::read_to_string(&hlsl).with_context(|| hlsl.display().to_string())?;
        let (text, sites, reads) = rewrite(&source).with_context(|| hlsl.display().to_string())?;
        if sites == 0 || reads == 0 {
            bail!("{}: declares positions but has {sites} sites and {reads} pool reads to rewrite", hlsl.display());
        }
        std::fs::write(to.join(format!("{stem}.hlsl")), text)?;
        std::fs::write(to.join(name), views)?;
        let interface = from.join(format!("{stem}.interface"));
        if interface.is_file() {
            std::fs::copy(&interface, to.join(format!("{stem}.interface")))?;
        }
        println!("{stem}: {sites} sites, {reads} pool reads -> position fetch");
        made += 1;
    }
    println!("{made} variants in {}", to.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "\
uint rt_triangle(uint copy, uint geometry, uint primitive)
{
    uint geometries = rt_pool.Load(copy);
    uint2 first = rt_pool.Load2(copy + 4u + 4u * geometry);
}
    uint rq1_tri = RT_NONE;
        if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
        {
            rq1_tri = rt_triangle(rt_instances0.Load(4u * rq.CommittedInstanceIndex()), rq.CommittedGeometryIndex(), rq.CommittedPrimitiveIndex());
        }
    bool b = rq1_tri != RT_NONE;
    uint a = rt_pool.Load(rq1_tri + 12u + 8u);
    uint c = (rt_pool.Load(rq1_tri + 4u)) + rt_pool.Load(rq1_tri + 0u);
    float3 d = asfloat(rt_pool.Load3(rq1_tri + 24u));
";

    #[test]
    fn rewrites_sites_and_reads() {
        let (text, sites, reads) = rewrite(SOURCE).unwrap();
        assert_eq!((sites, reads), (1, 4));
        assert!(text.starts_with("// SM 6.10 variant"));
        assert!(text.contains("    uint rq1_tri = RT_NONE;\n    float3 rq1_p0 = float3(0.0f, 0.0f, 0.0f), rq1_p1"));
        assert!(text.contains(
            "            rq1_tri = 0u; { BuiltInTrianglePositions rt_p = rq.CommittedTriangleObjectPositions(); rq1_p0 = rt_p.p0;"
        ));
        assert!(text.contains("uint a = asuint(rq1_p1.z);"));
        assert!(text.contains("uint c = (asuint(rq1_p0.y)) + asuint(rq1_p0.x);"));
        assert!(text.contains("float3 d = asfloat(asuint(rq1_p2));"));
        // The copy's own reads in rt_triangle stay (unused, so not compiled in).
        assert!(text.contains("rt_pool.Load(copy);") && text.contains("rt_pool.Load2(copy + 4u + 4u * geometry);"));
        assert!(!text.contains("rt_pool.Load(rq1_tri") && !text.contains("rt_triangle(rt_instances"));
    }

    #[test]
    fn refuses_what_it_cannot_rewrite() {
        let site = "            rq1_tri = rt_triangle(rt_instances0.Load(4u * rq.CommittedInstanceIndex()), 0, 0);\n";
        assert!(rewrite(site).is_err(), "a site outside a committed-triangle branch");
        assert!(rewrite("uint a = rt_pool.Load(rq1_tri + 36u);\n").is_err(), "past the triangle");
        assert!(rewrite("uint3 a = rt_pool.Load3(rq1_tri + 4u);\n").is_err(), "a float3 across vertices");
        assert!(rewrite("uint a = rt_pool.Load(rq1_tri + k);\n").is_err(), "an offset it cannot read");
    }

    #[test]
    fn finds_views_with_positions() {
        assert!(declares_positions("# k slot dword\n0 1 32 positions\n1 1 56\n"));
        assert!(!declares_positions("# 0 1 32 positions\n1 1 56\n"));
    }
}
