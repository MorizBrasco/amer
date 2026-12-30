//! What one program hands on to the next: the values named in the two containers, and whether they fit each other.
//!
//! D3D12 makes no pipeline of a pixel program that takes a value the program before it does not hand on, and without its debug layer it
//! says no more than "the parameter is incorrect". Here the reason has a name, and of the forms a mesh program has ([`super::joined`]) the
//! one a pixel program can stand behind is found.
//!
//! D3D12's rule is not the same behind the two kinds of first program (`values_are_matched_as_d3d12_matches_them` in [`super::pipelines`]
//! asks it and draws with what it takes):
//!
//! * behind a **vertex** program a value is found by its place: the same row under the same name, and the pixel program may take fewer of
//!   its components than there are;
//! * behind a **mesh** program it is found by its name, in whatever row and columns either program has it, but with as many components
//!   as are handed on, neither more nor fewer.
use std::fmt;

/// One value between two programs (an element of the container's signature part).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Value {
    /// In small letters: D3D12 tells names apart without regard to them.
    name: String,
    index: u32,
    /// What the hardware takes it for (`D3D_NAME`), 0 for a value of the programs' own.
    system: u32,
    /// Real number, whole number (`D3D_REGISTER_COMPONENT_TYPE`), and how exact it must be at least.
    kind: u32,
    precision: u32,
    row: u32,
    /// Its components of the row, a bit each.
    columns: u8,
}

/// What the hardware makes for a pixel program itself when nobody hands it on: which side is seen, the sample, the place in the triangle.
const MADE_BY_THE_HARDWARE: [u32; 3] = [9, 10, 23];
/// The number of the triangle: made by the hardware behind a vertex program, not behind a mesh program.
const PRIMITIVE_ID: u32 = 7;

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let columns: String = "xyzw".chars().enumerate().filter(|c| self.columns >> c.0 & 1 != 0).map(|c| c.1).collect();
        write!(f, "{}{} (row {}, {columns})", self.name, self.index, self.row)
    }
}

/// The values the program in container `code` hands on. (Those of its corners: no mesh program of the game hands on any of a triangle.)
pub fn handed_on(code: &[u8]) -> Result<Vec<Value>, String> {
    values(code, b"OSG1")
}

/// The values the program in container `code` takes from the one before it.
pub fn taken(code: &[u8]) -> Result<Vec<Value>, String> {
    values(code, b"ISG1")
}

/// Why a pixel program that takes `taken` cannot stand behind a program that hands on `handed`; none: it can.
pub fn misfit(handed: &[Value], taken: &[Value], behind_mesh: bool) -> Option<String> {
    taken.iter().find_map(|t| {
        if MADE_BY_THE_HARDWARE.contains(&t.system) || (t.system == PRIMITIVE_ID && !behind_mesh) {
            return None;
        }
        let Some(h) = handed.iter().find(|h| h.name == t.name && h.index == t.index) else {
            return Some(format!("the pixel program takes {t}, which nobody hands on"));
        };
        let found = if behind_mesh { h.columns.count_ones() == t.columns.count_ones() } else { h.row == t.row && t.columns & !h.columns == 0 };
        if !found {
            return Some(format!("the pixel program takes {t}, handed on as {h}"));
        }
        ((h.system, h.kind, h.precision) != (t.system, t.kind, t.precision)).then(|| format!("the pixel program takes {t} as another kind of value than is handed on"))
    })
}

fn values(code: &[u8], part: &[u8; 4]) -> Result<Vec<Value>, String> {
    read(code, part).ok_or_else(|| format!("a program whose {} part does not read", String::from_utf8_lossy(part)))
}

/// The container: `DXBC`, 16 bytes, two words, the number of its parts and where each lies; a part is its name, its length and that many
/// bytes. A signature part: the number of values, where they start, and 32 bytes for each; the names stand behind them.
fn read(code: &[u8], part: &[u8; 4]) -> Option<Vec<Value>> {
    fn word(data: &[u8], at: usize) -> Option<u32> {
        data.get(at..at.checked_add(4)?)?.try_into().ok().map(u32::from_le_bytes)
    }
    if !code.starts_with(b"DXBC") {
        return None;
    }
    let parts = word(code, 28)?;
    let mut found: &[u8] = &[];
    for i in 0..parts as usize {
        let at = word(code, 32 + 4 * i)? as usize;
        if code.get(at..at.checked_add(4)?)? == part {
            let len = word(code, at + 4)? as usize;
            found = code.get(at + 8..(at + 8).checked_add(len)?)?;
        }
    }
    // (A program that hands on or takes nothing may have no such part.)
    if found.is_empty() {
        return Some(Vec::new());
    }
    let (count, first) = (word(found, 0)? as usize, word(found, 4)? as usize);
    let mut out = Vec::new();
    for i in 0..count {
        let at = first.checked_add(32 * i)?;
        let name = found.get(word(found, at + 4)? as usize..)?;
        let name = &name[..name.iter().position(|&c| c == 0)?];
        out.push(Value {
            name: String::from_utf8_lossy(name).to_ascii_lowercase(),
            index: word(found, at + 8)?,
            system: word(found, at + 12)?,
            kind: word(found, at + 16)?,
            row: word(found, at + 20)?,
            columns: *found.get(at + 24)?,
            precision: word(found, at + 28)?,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(name: &str, index: u32, row: u32, columns: u8) -> Value {
        Value { name: name.to_owned(), index, system: 0, kind: 3, precision: 0, row, columns }
    }

    /// A container with these values in one part, behind another part.
    fn container(part: &[u8; 4], values: &[Value]) -> Vec<u8> {
        let mut names = Vec::new();
        let mut body: Vec<u8> = [values.len() as u32, 8].iter().flat_map(|w| w.to_le_bytes()).collect();
        for v in values {
            let at = 8 + 32 * values.len() + names.len();
            names.extend(v.name.to_ascii_uppercase().bytes().chain([0]));
            body.extend([0, at as u32, v.index, v.system, v.kind, v.row, u32::from(v.columns), v.precision].iter().flat_map(|w| w.to_le_bytes()));
        }
        body.extend(names);
        let mut out = b"DXBC".to_vec();
        out.extend([0; 20]);
        out.extend([0u32, 2, 40, 52].iter().flat_map(|w| w.to_le_bytes()));
        out.extend(b"OTHR\x04\0\0\0abcd");
        out.extend(part);
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }

    #[test]
    fn the_values_of_a_container_are_read() {
        let v = [value("texcoord", 3, 2, 0b0011), Value { system: 1, ..value("sv_position", 0, 0, 0xf) }];
        assert_eq!(handed_on(&container(b"OSG1", &v)).unwrap(), v);
        // A program without the part takes nothing.
        assert_eq!(taken(&container(b"OSG1", &v)).unwrap(), []);
        assert_eq!(v[0].to_string(), "texcoord3 (row 2, xy)");
        let whole = container(b"ISG1", &v);
        for n in 0..whole.len() {
            assert!(taken(&whole[..n]).is_err(), "cut at {n}");
        }
        let mut wild = whole.clone();
        for at in 28..whole.len() - 3 {
            wild[at..at + 4].copy_from_slice(&0xffff_fff0u32.to_le_bytes());
            let _ = taken(&wild);
            wild.copy_from_slice(&whole);
        }
    }

    #[test]
    fn a_pixel_program_stands_behind_one_that_hands_on_what_it_takes() {
        let handed = [value("texcoord", 0, 1, 0xf), Value { system: 1, ..value("sv_position", 0, 0, 0xf) }, Value { kind: 1, ..value("id", 0, 2, 1) }];
        for behind_mesh in [false, true] {
            let fits = |t: Value| misfit(&handed, &[t], behind_mesh);
            assert_eq!(misfit(&handed, &handed, behind_mesh), None);
            assert_eq!(fits(Value { system: 9, ..value("sv_isfrontface", 0, 5, 1) }), None);
            assert!(fits(value("texcoord", 1, 1, 1)).unwrap().contains("texcoord1 (row 1, x), which nobody hands on"));
            assert!(fits(value("id", 0, 2, 0b11)).unwrap().contains("handed on as id0 (row 2, x)"));
            assert!(fits(value("id", 0, 2, 1)).unwrap().contains("another kind"));
            // Elsewhere, and only a part: the one is right behind a mesh program, the other behind a vertex program.
            assert_eq!(fits(value("texcoord", 0, 3, 0xf)).is_none(), behind_mesh);
            assert_eq!(fits(Value { kind: 1, ..value("id", 0, 2, 0b100) }).is_none(), behind_mesh);
            assert_eq!(fits(value("texcoord", 0, 1, 0b0110)).is_none(), !behind_mesh);
            // The number of the triangle comes from the hardware behind a vertex program alone.
            assert_eq!(fits(Value { system: PRIMITIVE_ID, ..value("sv_primitiveid", 0, 3, 1) }).is_none(), !behind_mesh);
        }
        assert!(misfit(&handed, &[value("texcoord", 0, 3, 0xf)], false).unwrap().contains("texcoord0 (row 3, xyzw), handed on as texcoord0 (row 1, xyzw)"));
    }
}
