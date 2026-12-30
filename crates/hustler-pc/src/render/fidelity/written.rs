//! Programs of Fidelity's that were written by hand (`shaders/fidelity/`, each `<hash>.<stage>.hlsl` beside what Microsoft's compiler made of it).
//!
//! Such a program keeps to what the translation of the game's own program reads: its registers, words and samplers. So the game's program is
//! translated nevertheless, and only its code is taken away. What the code names of it goes into the bindings, and:
//!
//! * `<hash>.<stage>.views` says which structures for rays it traces besides, a line each: the number k of its register `t<248 + k>`, the title's
//!   root parameter with the table, and the word of the table the structure's record begins at; then `positions`, if it looks up the triangles it
//!   hits. A line `heap`: it traces structures it finds in the heap of views by their numbers too.
use larp_shader::emit::sites::{RTAS_VIEWS, SLOT_RTAS, USER_RTAS};
use larp_shader::emit::{
    self, EVERY_ENTRY, HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE, UserData,
};
use larp_shader::{Container, FourCC, RootType};

use super::super::bindings::{Bindings, POOL};

/// One written by hand.
pub(super) struct Written {
    pub code: &'static [u8],
    /// The text of the file beside it; nothing where there is none.
    pub views: &'static str,
}

/// A register a container says it uses (its part `PSV0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Used {
    /// 1 a sampler, 2 constants, 3 to 5 a view (typed, raw, structured), 6 and up an unordered one.
    kind: u32,
    space: u32,
    first: u32,
    last: u32,
}

impl Used {
    #[cfg(test)]
    pub(super) fn of(kind: u32, space: u32, first: u32, last: u32) -> Used {
        Used { kind, space, first, last }
    }

    /// Whether register `register` of class `b`, `t`, `u` or `s` is among them.
    pub(super) fn names(&self, class: char, space: u32, register: u32) -> bool {
        let of = match self.kind {
            1 => 's',
            2 => 'b',
            3..=5 => 't',
            _ => 'u',
        };
        class == of && space == self.space && (self.first..=self.last).contains(&register)
    }
}

/// What one of them reads, standing in for the game's own program in `container`.
pub(super) fn bindings(container: &[u8], written: &Written) -> Result<Bindings, String> {
    let used = used(written.code)?;
    let mut host = emit::translate_with_lists(container).map_err(|why| format!("the game's own does not translate ({why}), so nobody knows what it reads"))?;
    for view in views(written.views)? {
        declare(&mut host, view)?;
    }
    // How it reads its views its own code says: every buffer as a view in the heap, and nothing shown another way.
    host.half_views.clear();
    host.slot_views = host.user_data.iter().filter(|u| u.root == RootType::Table).map(|u| (u.slot, EVERY_ENTRY)).collect();
    if let Some(u) = used.iter().find(|u| !(u.first..=u.last).take(256).all(|r| declared(&host, u, r)) || u.last - u.first >= 256) {
        return Err(format!("it reads {u:?}, which the game's own does not"));
    }
    super::bindings::of(&host, Some(&used))
}

/// Whether the interface has register `register` of `u`.
fn declared(host: &HostShader, u: &Used, register: u32) -> bool {
    let root = |slots: &[u8]| u.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match u.kind {
        1 => u.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        2 => (u.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs),
        4 => root(&host.root_srvs),
        7 => root(&host.root_uavs),
        _ => false,
    }
}

/// The registers a container uses: in its part `PSV0` a head behind its length, then the number of registers, the length of a row, and the rows.
pub(super) fn used(code: &[u8]) -> Result<Vec<Used>, String> {
    let c = Container::parse(code).map_err(|e| format!("its container does not read: {e}"))?;
    let part = c.part(FourCC::PSV0).ok_or("it does not say what it reads")?.data;
    let word = |at: usize| part.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().expect("four bytes"))).ok_or_else(|| "what it reads is cut short".to_owned());
    let head = word(0)? as usize;
    let count = word(4 + head)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let row = word(8 + head)? as usize;
    if row < 16 {
        return Err(format!("what it reads stands in rows of {row} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + head + i * row;
            Ok(Used { kind: word(at)?, space: word(at + 4)?, first: word(at + 8)?, last: word(at + 12)? })
        })
        .collect()
}

/// A structure for rays a program declares beside what the game's own reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct View {
    k: u8,
    slot: u8,
    dword: u32,
    positions: bool,
}

/// The lines of a text without what is said about them (behind `#`), each in words.
fn lines(text: &str) -> impl Iterator<Item = (usize, Vec<&str>)> {
    text.lines().enumerate().map(|(n, line)| (n + 1, line.split('#').next().unwrap_or_default().split_whitespace().collect::<Vec<_>>())).filter(|(_, words)| !words.is_empty())
}

fn views(text: &str) -> Result<Vec<View>, String> {
    let mut views: Vec<View> = Vec::new();
    for (n, words) in lines(text) {
        if words == ["heap"] {
            continue;
        }
        let (numbers, positions) = match &words[..] {
            [k, slot, dword] => ([k, slot, dword], false),
            [k, slot, dword, "positions"] => ([k, slot, dword], true),
            _ => return Err(format!("line {n} of its views")),
        };
        let [k, slot, dword] = numbers.map(|w| w.parse::<u32>().ok());
        let (Some(k), Some(slot), Some(dword)) = (k.filter(|&k| k < u32::from(RTAS_VIEWS)), slot.and_then(|s| u8::try_from(s).ok()), dword.filter(|d| d % 8 == 0)) else {
            return Err(format!("line {n} of its views"));
        };
        if views.iter().any(|v| u32::from(v.k) == k) {
            return Err(format!("line {n} of its views: number {k} again"));
        }
        views.push(View { k: k as u8, slot, dword, positions });
    }
    Ok(views)
}

/// Adds a structure to what a program reads, as a translation that traces it itself has it.
fn declare(host: &mut HostShader, v: View) -> Result<(), String> {
    let root = RootType::Other(USER_RTAS + u32::from(v.k));
    match host.user_data.iter().find(|u| u.root == root) {
        Some(u) if (u.slot, u.dword) == (v.slot, v.dword) => {}
        Some(u) => return Err(format!("structure {} at word {} of table {}, which the game's own has at word {} of table {}", v.k, v.dword, v.slot, u.dword, u.slot)),
        None => {
            let index = host.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0);
            host.user_data.push(UserData { index, slot: v.slot, root, dword: v.dword });
        }
    }
    let register = SLOT_RTAS + v.k;
    let add = |to: &mut Vec<u8>, r: u8| {
        if !to.contains(&r) {
            to.push(r);
        }
    };
    add(&mut host.root_srvs, register);
    if v.positions {
        add(&mut host.root_uavs, register);
        add(&mut host.root_uavs, POOL);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::list;
    use super::*;

    #[test]
    fn the_files_beside_a_program_are_read() {
        let all = views("# what it is\n0 1 24\n heap # and more\n2 0 8 positions\n").unwrap();
        assert_eq!(all, [View { k: 0, slot: 1, dword: 24, positions: false }, View { k: 2, slot: 0, dword: 8, positions: true }]);
        for bad in ["4 1 24", "0 1 23", "0 1", "0 1 24 places", "0 1 24\n0 1 32", "x 1 24", "0 300 24"] {
            assert!(views(bad).is_err(), "{bad}");
        }
    }

    /// Whatever stands in the list can be read, and each program binds only what a root signature of ours can have.
    #[test]
    fn every_program_written_by_hand_says_what_it_reads() {
        let mut count = 0;
        for (hash, w) in list::all_written() {
            let used = used(w.code).unwrap_or_else(|why| panic!("{hash:016x}: {why}"));
            let views = views(w.views).unwrap_or_else(|why| panic!("{hash:016x}: {why}"));
            assert!(w.code.starts_with(b"DXBC"));
            for u in &used {
                assert!(u.last - u.first < 256, "{hash:016x}: {u:?}");
                match (u.kind, u.space) {
                    (1 | 2, 0) => {}
                    (2 | 4 | 7, 1) => {}
                    _ => panic!("{hash:016x}: {u:?}"),
                }
                for r in u.first..=u.last {
                    let structure = (u32::from(SLOT_RTAS)..u32::from(SLOT_RTAS + RTAS_VIEWS)).contains(&r);
                    if u.kind == 4 && u.space == 1 && structure {
                        assert!(views.iter().any(|v| u32::from(SLOT_RTAS + v.k) == r), "{hash:016x}: t{r} without its line");
                    }
                    if u.kind == 7 && u.space == 1 && r >= 128 {
                        let place = views.iter().any(|v| v.positions && u32::from(SLOT_RTAS + v.k) == r);
                        assert!(place || (r == u32::from(POOL) && views.iter().any(|v| v.positions)), "{hash:016x}: u{r}, which nothing here stands for");
                    }
                }
            }
            count += 1;
        }
        assert!(count > 0);
    }
}
