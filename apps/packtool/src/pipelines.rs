//! `render.pipelines`: the pipelines the game was ever seen to create, which its program compiles before play. The same format as a PC's own list
//! `created-pipelines.bin`. `crates/hustler-pc/src/render/created.rs` reads and writes it.
//!
//! All numbers little endian: `VICPSOS1`, then each pipeline behind its length (u32): the number of its programs (u8), for each the stage (u8, [`STAGES`])
//! and the hash (u64); one byte that says how the engine passed it; then the parts of its description, each a type (u32, the numbers of a pipeline state
//! stream of D3D12), a length (u32) and its bytes.
use std::collections::HashSet;
use std::path::Path;

use crate::pack::at;

pub const TAG: &[u8; 8] = b"VICPSOS1";
pub const STAGES: [&str; 8] = ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];

/// How many bytes of a part's description count, by its type; what is behind is padding.
const SIZES: [(u32, usize); 8] = [(4, 16), (8, 328), (9, 4), (10, 44), (14, 4), (15, 36), (16, 4), (17, 8)];
const DEPTH: (u32, usize) = (21, 56);
const BLEND: u32 = 8;

type Result<T> = std::result::Result<T, String>;

pub fn read(path: &Path) -> Result<Vec<Vec<u8>>> {
    let bytes = std::fs::read(path).map_err(at(path))?;
    let mut rest = bytes.strip_prefix(TAG).ok_or_else(|| format!("{}: this is no list of pipelines", path.display()))?;
    let mut all = Vec::new();
    // (A list grows while the game runs: one that was cut off has a piece of a pipeline at its end.)
    while let Some((len, behind)) = rest.split_first_chunk::<4>()
        && let Some((one, next)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize)
    {
        all.push(one.to_vec());
        rest = next;
    }
    Ok(all)
}

pub fn write(to: &Path, all: &[Vec<u8>]) -> Result<u64> {
    let mut bytes = TAG.to_vec();
    for one in all {
        bytes.extend((one.len() as u32).to_le_bytes());
        bytes.extend(one);
    }
    let new = to.with_extension("new");
    std::fs::write(&new, &bytes).map_err(at(&new))?;
    std::fs::rename(&new, to).map_err(at(to))?;
    Ok(bytes.len() as u64)
}

/// The programs of a pipeline: the stage's number and the hash.
pub fn programs(one: &[u8]) -> Option<Vec<(u8, u64)>> {
    let (&n, rest) = one.split_first()?;
    let list = rest.get(..9 * usize::from(n))?;
    list.chunks_exact(9).map(|p| (usize::from(p[0]) < STAGES.len()).then(|| (p[0], u64::from_le_bytes(p[1..].try_into().expect("eight bytes"))))).collect()
}

/// `mesh=0123456789abcdef pixel=…`
pub fn says(one: &[u8]) -> String {
    programs(one).map_or("?".into(), |p| p.iter().map(|(stage, hash)| format!("{}={hash:016x}", STAGES[usize::from(*stage)])).collect::<Vec<_>>().join(" "))
}

/// What counts of a pipeline: two that differ only in bytes nobody set, or in the order of their parts, are one. None: it cannot be read.
fn counts(one: &[u8]) -> Option<Vec<u8>> {
    let head = 1 + 9 * programs(one)?.len();
    let mut rest = one.get(head + 1..)?;
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let (kind, len) = (word(rest, 0)?, word(rest, 4)? as usize);
        let mut part = rest.get(8..8 + len)?.to_vec();
        rest = &rest[8 + len..];
        let size = SIZES.iter().chain([&DEPTH]).find(|(of, _)| *of == kind);
        part.truncate(size.map_or(part.len(), |s| s.1));
        if kind == DEPTH.0 && part.len() >= 20 {
            part[18..20].fill(0);
        }
        if kind == BLEND {
            // (Eight targets of forty bytes behind two numbers: the write mask is one byte.)
            (0..8).filter_map(|i| part.get_mut(8 + 40 * i + 37..8 + 40 * i + 40).map(|p| p.fill(0))).count();
        }
        parts.push((kind, part));
    }
    parts.sort();
    let mut key = one[..head].to_vec();
    for (kind, part) in parts {
        key.extend(kind.to_le_bytes());
        key.extend((part.len() as u32).to_le_bytes());
        key.extend(part);
    }
    Some(key)
}

fn word(from: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*from.get(at..)?.first_chunk()?))
}

/// All pipelines of some lists, each once, the first of its kind as it stands; and of each list how many it had, how many were new, how many cannot be read.
pub fn join(lists: &[Vec<Vec<u8>>]) -> (Vec<Vec<u8>>, Vec<[usize; 3]>) {
    let (mut have, mut all, mut said) = (HashSet::new(), Vec::new(), Vec::new());
    for list in lists {
        let mut n = [list.len(), 0, 0];
        for one in list {
            match counts(one) {
                None => n[2] += 1,
                Some(key) => {
                    if have.insert(key) {
                        n[1] += 1;
                        all.push(one.clone());
                    }
                }
            }
        }
        said.push(n);
    }
    (all, said)
}

/// A line for each pipeline: its programs for people, and all of it in hexadecimal digits.
pub fn text(all: &[Vec<u8>]) -> String {
    let mut text = String::from("# one pipeline a line; what counts is the last word (take a line out, and that pipeline is not packed)\n");
    for one in all {
        text += &format!("{} {}\n", says(one), one.iter().map(|b| format!("{b:02x}")).collect::<String>());
    }
    text
}

pub fn of_text(text: &str) -> Result<Vec<Vec<u8>>> {
    let line = |(n, line): (usize, &str)| {
        let digits = line.split_whitespace().next_back()?;
        if line.starts_with('#') {
            return None;
        }
        let bytes = digits.as_bytes().chunks(2).map(|two| std::str::from_utf8(two).ok().filter(|t| t.len() == 2).and_then(|t| u8::from_str_radix(t, 16).ok()));
        Some(bytes.collect::<Option<Vec<u8>>>().filter(|one| counts(one).is_some()).ok_or_else(|| format!("line {}: this is no pipeline", n + 1)))
    };
    text.lines().enumerate().filter_map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::tests::folder;

    fn pipeline(of: &[(u8, u64)], parts: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut one = vec![of.len() as u8];
        for (stage, hash) in of {
            one.push(*stage);
            one.extend(hash.to_le_bytes());
        }
        one.push(1);
        for (kind, bytes) in parts {
            one.extend(kind.to_le_bytes());
            one.extend((bytes.len() as u32).to_le_bytes());
            one.extend(bytes);
        }
        one
    }

    #[test]
    fn bytes_nobody_set_make_no_other_pipeline() {
        let of = [(7, 0xAB), (1, 0xCD)];
        let blend = |mask: u8, behind: u8| {
            let mut b = vec![0; 328];
            (b[8 + 36], b[8 + 37]) = (mask, behind);
            (8, b)
        };
        let depth = |mask: u8, behind: u8| {
            let mut d = vec![0; 60];
            (d[17], d[18], d[59]) = (mask, behind, behind);
            (21, d)
        };
        let one = pipeline(&of, &[blend(15, 0), depth(255, 0)]);
        let same = pipeline(&of, &[depth(255, 9), blend(15, 9)]);
        let others = [pipeline(&of, &[blend(7, 0), depth(255, 0)]), pipeline(&of, &[blend(15, 0), depth(1, 0)]), pipeline(&of[..1], &[blend(15, 0), depth(255, 0)])];
        let (all, said) = join(&[vec![one.clone(), same.clone()], vec![same, others[0].clone(), vec![2, 7]], others.to_vec()]);
        assert_eq!(all, [vec![one.clone()], others.to_vec()].concat());
        assert_eq!(said, [[2, 1, 0], [3, 1, 1], [3, 2, 0]]);
        assert_eq!(says(&one), "mesh=00000000000000ab pixel=00000000000000cd");
    }

    #[test]
    fn a_list_comes_back_from_its_text() {
        let at = folder("list");
        let all = vec![pipeline(&[(5, 1)], &[]), pipeline(&[(0, 2), (1, 3)], &[(9, vec![3, 0, 0, 0])])];
        let [first, second] = ["a.pipelines", "b.pipelines"].map(|n| at.join(n));
        write(&first, &all).unwrap();
        write(&second, &of_text(&text(&read(&first).unwrap())).unwrap()).unwrap();
        let bytes = std::fs::read(&first).unwrap();
        assert_eq!(bytes, std::fs::read(&second).unwrap());
        assert_eq!(read(&second).unwrap(), all);
        // One that was cut off keeps what is whole.
        std::fs::write(&second, &bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(read(&second).unwrap(), all[..1]);
        assert!(of_text("compute=1 0x").unwrap_err().contains("line 1") && of_text("# nothing\n\n").unwrap().is_empty());
        std::fs::write(&second, b"HUSTLER2").unwrap();
        assert!(read(&second).is_err());
        let _ = std::fs::remove_dir_all(&at);
    }
}
