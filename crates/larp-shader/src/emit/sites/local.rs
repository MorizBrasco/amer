// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Entries of the sites table read from files on this computer (`LARP_SITES_LOCAL`): what the
//! site finder (`derive`, `LARP_SITES_WRITE`) wrote for a program of the user's own dump. A file
//! is the text of one table entry, as `sites/table/<hash>.rs` holds it and as the finder prints
//! it; nothing in it is code. An entry read here is held to everything a listed entry is: the
//! checker (`check_all`) proves it against the program before a walk is replaced, and a program
//! whose entry it refuses is translated with its walks.

use super::{Body, Commit, Entry, Field, Meaning, Site, Tmin};

/// Entries read from files at most (the table's places past the listed programs: a program's
/// place is an index other crates size arrays by, [`super::PROGRAMS`]).
pub(super) const MAX: usize = 64;

/// Whether only the files' entries are used (`LARP_SITES_LOCAL_ONLY=1`: the listed table set
/// aside, to try the finder's entries for programs the table lists).
pub(super) fn only() -> bool {
    std::env::var("LARP_SITES_LOCAL_ONLY").is_ok_and(|v| v.trim() == "1")
}

fn leak<T>(v: Vec<T>) -> &'static [T] {
    Box::leak(v.into_boxed_slice())
}

/// A number as an entry's text may write it: decimal or `0x`, with `_`; one of the names the
/// table's files use (the ray flags, `RAY_SGPR`, `MASK_SGPR`, `HEAP_VIEW`, `u32::MAX`, and
/// `heap(n)`, `mask_s(n)`, `ray_s(n)`);
/// `a << b`; and any of those joined by `|`.
fn number(s: &str) -> Result<u64, String> {
    fn one(s: &str) -> Result<u64, String> {
        let t = s.trim();
        if let Some((a, b)) = t.split_once("<<") {
            return Ok(one(a)? << one(b)?);
        }
        // (the table's shorthands: a view at a heap slot, a mask or a ray part in a scalar)
        for (name, f) in [("heap", 0), ("mask_s", 1), ("ray_s", 2)] {
            if let Some(x) = t.strip_prefix(name).and_then(|x| x.strip_prefix('(')).and_then(|x| x.strip_suffix(')')) {
                let v = one(x)?;
                return Ok(match f {
                    1 => u64::from(super::mask_s(v as u8)),
                    2 => u64::from(super::ray_s(v as u8)),
                    _ => super::heap(v as usize) as u64,
                });
            }
        }
        Ok(match t {
            "FORCE_OPAQUE" => u64::from(super::FORCE_OPAQUE),
            "FORCE_NON_OPAQUE" => u64::from(super::FORCE_NON_OPAQUE),
            "ACCEPT_FIRST_HIT_AND_END_SEARCH" => u64::from(super::ACCEPT_FIRST_HIT_AND_END_SEARCH),
            "CULL_BACK_FACING_TRIANGLES" => u64::from(super::CULL_BACK_FACING_TRIANGLES),
            "CULL_FRONT_FACING_TRIANGLES" => u64::from(super::CULL_FRONT_FACING_TRIANGLES),
            "CULL_NON_OPAQUE" => u64::from(super::CULL_NON_OPAQUE),
            "SKIP_PROCEDURAL_PRIMITIVES" => u64::from(super::SKIP_PROCEDURAL_PRIMITIVES),
            "RAY_SGPR" => u64::from(super::RAY_SGPR),
            "MASK_SGPR" => u64::from(super::MASK_SGPR),
            "HEAP_VIEW" => super::HEAP_VIEW as u64,
            "u32::MAX" => u64::from(u32::MAX),
            _ => {
                let t = t.replace('_', "");
                let r = match t.strip_prefix("0x") {
                    Some(h) => u64::from_str_radix(h, 16),
                    None => t.parse::<u64>(),
                };
                r.map_err(|_| format!("not a number: {s:?}"))?
            }
        })
    }
    s.split('|').map(one).try_fold(0, |all, n| Ok(all | n?))
}

/// The text as one field a line: comments taken away, and a field written over several lines
/// (a list an item a line, flags joined by `|`) put on one. A field ends at the `,` that
/// closes it; the lines that open or close an entry, a site or a body stand alone.
fn lines_of(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut held = String::new();
    for raw in text.lines() {
        let line = raw.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let alone = matches!(line, "Entry {" | "Site {" | "sites: &[" | "body: Some(Body {" | "&[") || line.starts_with('}') || line.starts_with(']');
        if held.is_empty() && alone {
            out.push(line.to_string());
            continue;
        }
        if !held.is_empty() {
            held.push(' ');
        }
        held.push_str(line);
        let depth = held.chars().fold(0i32, |d, c| match c {
            '(' | '[' | '{' => d + 1,
            ')' | ']' | '}' => d - 1,
            _ => d,
        });
        if depth <= 0 && held.ends_with(',') {
            out.push(std::mem::take(&mut held));
        }
    }
    if !held.is_empty() {
        out.push(held);
    }
    out
}

/// `&[a, b]` or `[a, b]`: its numbers.
fn list(s: &str) -> Result<Vec<u64>, String> {
    let inner = s.trim().trim_start_matches('&').strip_prefix('[').and_then(|x| x.strip_suffix(']')).ok_or_else(|| format!("not a list: {s:?}"))?;
    inner.split(',').map(str::trim).filter(|x| !x.is_empty()).map(number).collect()
}

/// `&[(a, X), (b, Y(k))]`: each pair's two parts as text.
fn pairs(s: &str) -> Result<Vec<(String, String)>, String> {
    let inner = s.trim().trim_start_matches('&').strip_prefix('[').and_then(|x| x.strip_suffix(']')).ok_or_else(|| format!("not a list: {s:?}"))?;
    let mut out = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    for (i, c) in inner.char_indices() {
        match c {
            '(' => {
                if depth == 0 {
                    start = i + 1;
                }
                depth += 1;
            }
            ')' => {
                depth = depth.checked_sub(1).ok_or_else(|| format!("a stray ')' in {s:?}"))?;
                if depth == 0 {
                    let (a, b) = inner[start..i].split_once(',').ok_or_else(|| format!("not a pair: {:?}", &inner[start..i]))?;
                    out.push((a.trim().to_string(), b.trim().to_string()));
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(format!("an open '(' in {s:?}"));
    }
    Ok(out)
}

fn meaning(s: &str) -> Result<Meaning, String> {
    Ok(match s.trim_start_matches("Meaning::") {
        "Hit" => Meaning::Hit,
        "Instance" => Meaning::Instance,
        "Zero" => Meaning::Zero,
        "CommittedTOrEntry" => Meaning::CommittedTOrEntry,
        "T" => Meaning::T,
        "HitKind" => Meaning::HitKind,
        "Facing" => Meaning::Facing,
        "BaryI" => Meaning::BaryI,
        "BaryJ" => Meaning::BaryJ,
        "Offset" => Meaning::Offset,
        "Stack" => Meaning::Stack,
        other => return Err(format!("no such meaning: {other:?}")),
    })
}

fn field(s: &str) -> Result<Field, String> {
    let t = s.trim_start_matches("Field::");
    let (name, k) = match t.split_once('(') {
        Some((n, rest)) => (n, Some(number(rest.trim_end_matches(')'))? as u8)),
        None => (t, None),
    };
    Ok(match (name, k) {
        ("InstanceId", None) => Field::InstanceId,
        ("Contribution", None) => Field::Contribution,
        ("Base", None) => Field::Base,
        ("InstanceIndex", None) => Field::InstanceIndex,
        ("Geometry", None) => Field::Geometry,
        ("Primitive", None) => Field::Primitive,
        ("TriangleOrder", None) => Field::TriangleOrder,
        ("Scale", None) => Field::Scale,
        ("ObjectToWorld", Some(k)) => Field::ObjectToWorld(k),
        ("TriangleVertex", Some(k)) => Field::TriangleVertex(k),
        _ => return Err(format!("no such field: {s:?}")),
    })
}

fn meanings(s: &str) -> Result<&'static [(u8, Meaning)], String> {
    Ok(leak(pairs(s)?.iter().map(|(r, m)| Ok((number(r)? as u8, meaning(m)?))).collect::<Result<Vec<_>, String>>()?))
}

fn fields(s: &str) -> Result<&'static [(usize, Field)], String> {
    Ok(leak(pairs(s)?.iter().map(|(o, f)| Ok((number(o)? as usize, field(f)?))).collect::<Result<Vec<_>, String>>()?))
}

fn option(s: &str) -> Result<Option<u64>, String> {
    match s.trim() {
        "None" => Ok(None),
        t => t.strip_prefix("Some(").and_then(|x| x.strip_suffix(')')).ok_or_else(|| format!("not an option: {s:?}")).and_then(number).map(Some),
    }
}

fn inside<'a>(s: &'a str, open: &str, close: &str) -> Result<&'a str, String> {
    s.trim().strip_prefix(open).and_then(|x| x.strip_suffix(close)).ok_or_else(|| format!("expected {open}..{close}: {s:?}"))
}

/// One entry from its text.
pub(super) fn parse(text: &str) -> Result<Entry, String> {
    let mut hash = None;
    let (mut unread, mut own_lanes, mut unrolled) = (None, None, None);
    let mut sites: Vec<Site> = Vec::new();
    // The site being read: its fields by name, and its body's.
    let mut site: Option<Vec<(String, String)>> = None;
    let mut body: Option<Vec<(String, String)>> = None;
    let mut done_body: Option<Option<Body>> = None;
    let get = |m: &[(String, String)], k: &str| m.iter().find(|x| x.0 == k).map(|x| x.1.clone()).ok_or_else(|| format!("no {k}"));
    for line in lines_of(text) {
        let line = line.as_str();
        match line {
            "Entry {" | "sites: &[" | "]," | "}" => continue,
            "Site {" => {
                site = Some(Vec::new());
                done_body = None;
                continue;
            }
            "body: None," if site.is_some() => {
                done_body = Some(None);
                continue;
            }
            "body: Some(Body {" if site.is_some() => {
                body = Some(Vec::new());
                continue;
            }
            "})," if body.is_some() => {
                let b = body.take().unwrap_or_default();
                let commit = get(&b, "commit")?;
                let commit = match (inside(&commit, "Commit::Eq(", ")"), inside(&commit, "Commit::Ne(", ")")) {
                    (Ok(v), _) => Commit::Eq(number(v)? as u32),
                    (_, Ok(v)) => Commit::Ne(number(v)? as u32),
                    _ => return Err(format!("not a commit: {commit:?}")),
                };
                done_body = Some(Some(Body {
                    c: number(&get(&b, "c")?)? as usize,
                    j: number(&get(&b, "j")?)? as usize,
                    decision: number(&get(&b, "decision")?)? as u8,
                    commit,
                    candidates: meanings(&get(&b, "candidates")?)?,
                    loads: fields(&get(&b, "loads")?)?,
                    scalars: meanings(&get(&b, "scalars")?)?,
                }));
                continue;
            }
            "}," if site.is_some() => {
                let s = site.take().unwrap_or_default();
                let ray: [u16; 7] = list(&get(&s, "ray")?)?.iter().map(|&r| r as u16).collect::<Vec<_>>().try_into().map_err(|_| "a ray is seven registers".to_string())?;
                let tmin = get(&s, "tmin")?;
                let tmin = if let Ok(c) = inside(&tmin, "Tmin::Const(", ")") {
                    Tmin::Const(c.trim().parse::<f32>().map_err(|_| format!("not a number: {c:?}"))?)
                } else {
                    let r = inside(&tmin, "Tmin::Reg {", "}")?;
                    let part = |k: &str| r.split(',').find_map(|x| x.trim().strip_prefix(k)).ok_or_else(|| format!("no {k} in {tmin:?}")).and_then(number);
                    Tmin::Reg { reg: part("reg:")? as u8, test: part("test:")? as usize }
                };
                sites.push(Site {
                    entry: number(&get(&s, "entry")?)? as usize,
                    exit: number(&get(&s, "exit")?)? as usize,
                    test: number(&get(&s, "test")?)? as usize,
                    bottom: option(&get(&s, "bottom")?)?.map(|b| b as usize),
                    ray,
                    view: number(&get(&s, "view")?)? as usize,
                    roots: leak(list(&get(&s, "roots")?)?.iter().map(|&r| r as usize).collect()),
                    flags: number(&get(&s, "flags")?)? as u32,
                    lane_flags: option(&get(&s, "lane_flags")?)?.map(|r| r as u8),
                    mask: number(&get(&s, "mask")?)? as u32,
                    tmin,
                    outputs: meanings(&get(&s, "outputs")?)?,
                    loads: fields(&get(&s, "loads")?)?,
                    body: done_body.take().ok_or("a site without its body line")?,
                    group: leak(list(&get(&s, "group")?)?.iter().map(|&g| g as usize).collect()),
                });
                continue;
            }
            "}," => continue,
            _ => {}
        }
        let (key, value) = line.split_once(':').ok_or_else(|| format!("not a field: {line:?}"))?;
        let value = value.trim().trim_end_matches(',').trim().to_string();
        if let Some(b) = body.as_mut() {
            b.push((key.to_string(), value));
        } else if let Some(s) = site.as_mut() {
            s.push((key.to_string(), value));
        } else {
            match key {
                "hash" => hash = Some(number(&value)?),
                "unread" => unread = Some(leak(list(&value)?.iter().map(|&r| r as u8).collect())),
                "own_lanes" => own_lanes = Some(leak(list(&value)?.iter().map(|&o| o as usize).collect())),
                "unrolled" => unrolled = Some(leak(list(&value)?.iter().map(|&o| o as usize).collect())),
                other => return Err(format!("no such field of an entry: {other:?}")),
            }
        }
    }
    if site.is_some() || body.is_some() {
        return Err("the text ends inside a site".into());
    }
    if sites.is_empty() {
        return Err("no sites".into());
    }
    for (k, s) in sites.iter().enumerate() {
        if s.group.iter().any(|&g| g >= sites.len() || g == k) {
            return Err(format!("site {k}: a group names a site that is not another of the entry's"));
        }
    }
    Ok(Entry { hash: hash.ok_or("no hash")?, unread: unread.ok_or("no unread")?, own_lanes: own_lanes.ok_or("no own_lanes")?, unrolled: unrolled.ok_or("no unrolled")?, sites: leak(sites) })
}

/// The entries of the files in `LARP_SITES_LOCAL` (`<16 hex digits>.sites`, the program's hash),
/// in the order of their hashes: at most [`MAX`], none for a program `listed` already.
pub(super) fn load(listed: &dyn Fn(u64) -> bool) -> Vec<Entry> {
    let Some(dir) = std::env::var_os("LARP_SITES_LOCAL").filter(|d| !d.is_empty()) else { return Vec::new() };
    let Ok(read) = std::fs::read_dir(&dir) else {
        eprintln!("RT-LOCAL: LARP_SITES_LOCAL: the folder {} cannot be read", std::path::Path::new(&dir).display());
        return Vec::new();
    };
    let mut files: Vec<(u64, std::path::PathBuf)> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "sites"))
        .filter_map(|p| {
            let stem = p.file_stem()?.to_str()?.to_string();
            (stem.len() == 16).then(|| u64::from_str_radix(&stem, 16).ok()).flatten().map(|h| (h, p))
        })
        .collect();
    files.sort();
    let mut out: Vec<Entry> = Vec::new();
    for (h, path) in files {
        if listed(h) {
            eprintln!("RT-LOCAL {h:016x}: not read: the program is in the table");
            continue;
        }
        if out.len() == MAX {
            eprintln!("RT-LOCAL {h:016x}: not read: {MAX} entries from files already");
            continue;
        }
        match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| parse(&t)) {
            Ok(e) if e.hash == h => {
                eprintln!("RT-LOCAL {h:016x}: {} sites read from {}", e.sites.len(), path.display());
                out.push(e);
            }
            Ok(e) => eprintln!("RT-LOCAL {h:016x}: not read: the file's entry is for {:016x}", e.hash),
            Err(why) => eprintln!("RT-LOCAL {h:016x}: not read: {why}"),
        }
    }
    out
}

/// Writes an entry's text (the finder's, accepted by the checker) to `LARP_SITES_WRITE`, where
/// that names a folder: `<hash>.sites`.
pub(super) fn write(hash: u64, text: &str, notes: &[String]) {
    let Some(dir) = std::env::var_os("LARP_SITES_WRITE").filter(|d| !d.is_empty()) else { return };
    let dir = std::path::PathBuf::from(dir);
    let mut t = String::from("// An entry of larp's sites table for one program, as the site finder read it from this\n// computer's own copy of the program (LARP_SITES_DERIVE=1, LARP_SITES_WRITE). Data only; the\n// translator checks it against the program before it uses it (LARP_SITES_LOCAL).\n");
    for n in notes {
        t.push_str("// ");
        t.push_str(n);
        t.push('\n');
    }
    t.push_str(text.trim_end().trim_end_matches(','));
    t.push('\n');
    let path = dir.join(format!("{hash:016x}.sites"));
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, t)) {
        eprintln!("RT-LOCAL {hash:016x}: not written to {}: {e}", path.display());
    }
    // (an earlier run's refusal no longer stands)
    let _ = std::fs::remove_file(dir.join(format!("{hash:016x}.refused.txt")));
}

/// Where the finder's entry for a program is not accepted: why, to `<hash>.refused.txt` in
/// `LARP_SITES_WRITE` (the program is then translated with its walks; an entry an earlier run
/// wrote for it is taken away, since this run's finder no longer stands behind it).
pub(super) fn refused(hash: u64, why: &[String]) {
    let Some(dir) = std::env::var_os("LARP_SITES_WRITE").filter(|d| !d.is_empty()) else { return };
    let dir = std::path::PathBuf::from(dir);
    let mut t = format!("The site finder's entry for program {hash:016x} was not accepted, so no entry was written and the\nprogram keeps its own traversal (translated with its walks).\n\n");
    for l in why {
        t.push_str(l);
        t.push('\n');
    }
    let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join(format!("{hash:016x}.refused.txt")), t));
    let _ = std::fs::remove_file(dir.join(format!("{hash:016x}.sites")));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every listed entry, written as the finder writes an entry and read back, is the entry.
    #[test]
    fn listed_entries_round_trip() {
        for e in super::super::LISTED {
            let text = super::super::derive::rust(e);
            let back = parse(&text).unwrap_or_else(|why| panic!("{:016x}: {why}", e.hash));
            assert_eq!(back.hash, e.hash);
            assert_eq!((back.unread, back.own_lanes, back.unrolled), (e.unread, e.own_lanes, e.unrolled), "{:016x}", e.hash);
            assert_eq!(format!("{:?}", back.sites), format!("{:?}", e.sites), "{:016x}", e.hash);
        }
    }

    /// The table's own files (flag names, lists an item a line, comments) read as the entries
    /// they are: a file of the table and a file `LARP_SITES_LOCAL` reads are one format.
    #[test]
    fn the_tables_files_read_as_their_entries() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/sites/table");
        let mut read = 0;
        for file in std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()) {
            let text = std::fs::read_to_string(&file).unwrap();
            let back = parse(&text).unwrap_or_else(|why| panic!("{}: {why}", file.display()));
            let e = super::super::LISTED.iter().find(|e| e.hash == back.hash).unwrap_or_else(|| panic!("{}: not listed", file.display()));
            assert_eq!((back.unread, back.own_lanes, back.unrolled), (e.unread, e.own_lanes, e.unrolled), "{}", file.display());
            assert_eq!(format!("{:?}", back.sites), format!("{:?}", e.sites), "{}", file.display());
            read += 1;
        }
        assert_eq!(read, super::super::LISTED.len());
    }

    /// A text that is not an entry is refused with a reason, not read in part.
    #[test]
    fn broken_text_is_refused() {
        let text = super::super::derive::rust(&super::super::LISTED[0]);
        assert!(parse("").is_err());
        assert!(parse(&text.replace("Meaning::Hit", "Meaning::Hot")).is_err());
        assert!(parse(&text[..text.len() / 2]).is_err());
        let without_flags: String = text.lines().filter(|l| !l.trim_start().starts_with("flags:")).collect::<Vec<_>>().join("\n");
        assert!(parse(&without_flags).is_err());
    }
}
