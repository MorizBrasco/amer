//! The console's programs made here, for tests (as Fidelity's `larp-shader/tests/page_boundaries` makes them).

fn write_word(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_qword(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

const RECORD: usize = 0x68;
const STAGE_DATA: usize = RECORD + 0x54;

/// The record of one program that begins at `code` in what is packed, and where the place of a record of its stage stands. Its waves have 32 lanes.
fn record(slot: usize, code: usize, words: usize, vgprs: u16, layout: usize) -> Vec<u8> {
    let mut payload = vec![0; code];
    write_qword(&mut payload, 0, 6);
    for slot in [0x08, 0x10, 0x18, 0x20, 0x28, 0x30, 0x48, 0x60] {
        write_qword(&mut payload, slot, 0xDEAD_BEEF_DEAD_BEEF);
    }
    write_qword(&mut payload, slot, RECORD as u64);
    write_qword(&mut payload, RECORD, code as u64);
    write_qword(&mut payload, RECORD + 8, (words * 4) as u64);
    write_word(&mut payload, RECORD + 0x14, 1 << 5);
    write_qword(&mut payload, RECORD + 0x28, layout as u64);
    write_word(&mut payload, RECORD + 0x38, 1);
    write_word(&mut payload, RECORD + 0x50, u32::from(vgprs));
    payload
}

/// Puts GFX10 instructions and one root parameter of four constants (s0 to s3) into a container as the game's programs come in.
pub(super) fn container(code: &[u32], vgprs: u16, rsrc2: u32, threads: [u32; 3]) -> Vec<u8> {
    const ROOT_LAYOUT: usize = STAGE_DATA + 0x34;
    const CODE: usize = ROOT_LAYOUT + 20;
    let mut payload = record(0x60, CODE, code.len(), vgprs, ROOT_LAYOUT);
    write_word(&mut payload, STAGE_DATA + 0x24, rsrc2);
    for (axis, size) in threads.into_iter().enumerate() {
        write_word(&mut payload, STAGE_DATA + 0x28 + 4 * axis, size);
    }
    write_word(&mut payload, ROOT_LAYOUT + 8, 4); // s[0:3].
    around(payload, code, 0x50066, &[])
}

/// A pixel program of one colour. It has its weights in v0 and v1, its place in the picture in v2 and v3, two texture coordinates (`TEXCOORD0`) as
/// attribute 0, and in s0 the table at the title's root parameter 0, of which it reads a texture at entry 0.
pub(in super::super) fn pixel(code: &[u32], vgprs: u16) -> Vec<u8> {
    const PATCHES: usize = STAGE_DATA + 0x14c;
    const ROOT_LAYOUT: usize = PATCHES + 8 * 404;
    const USED: usize = ROOT_LAYOUT + 20;
    const CODE: usize = USED + 20;
    let mut payload = record(0x30, CODE, code.len(), vgprs, ROOT_LAYOUT);
    // (Row 1 of what comes in: x and y.)
    payload[STAGE_DATA + 0x24..STAGE_DATA + 0x28].copy_from_slice(&[6, 1, 3, 0]);
    write_word(&mut payload, STAGE_DATA + 0x124, 1);
    // What the card loads: weights at the pixel's middle, x and y.
    write_word(&mut payload, STAGE_DATA + 0x134, 1 << 1 | 1 << 8 | 1 << 9);
    write_word(&mut payload, STAGE_DATA + 0x13c, 0xf);
    for target in 0..8 {
        write_word(&mut payload, PATCHES + 404 * target, u32::MAX);
    }
    write_word(&mut payload, ROOT_LAYOUT, 3); // A table,
    write_word(&mut payload, ROOT_LAYOUT + 8, 1); // in s0.
    write_qword(&mut payload, RECORD + 0x30, USED as u64);
    write_word(&mut payload, RECORD + 0x3c, 1);
    payload[USED + 1] = 3;
    payload[USED + 16] = 8;
    let row = |name: u32, value: u32, register: u32, mask: u8| -> Vec<u8> {
        [0, name, 0, value, 3, register, u32::from(mask) | u32::from(mask) << 8, 0].into_iter().flat_map(u32::to_le_bytes).collect()
    };
    let signature = |rows: &[Vec<u8>], names: &[u8]| [&(rows.len() as u32).to_le_bytes()[..], &8u32.to_le_bytes(), &rows.concat(), names].concat();
    let takes = signature(&[row(72, 1, 0, 0xf), row(84, 0, 1, 3)], b"SV_Position\0TEXCOORD\0\0\0");
    let gives = signature(&[row(40, 64, 0, 0xf)], b"SV_Target\0\0\0");
    around(payload, code, 0x66, &[(*b"ISG1", takes), (*b"OSG1", gives)])
}

/// The container around a program: packed, in the part of the code, and other parts behind that.
fn around(mut payload: Vec<u8>, code: &[u32], model: u32, others: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    payload.extend(code.iter().flat_map(|word| word.to_le_bytes()));
    let mut fssm = b"FSSM".to_vec();
    fssm.extend(0x101_u32.to_le_bytes());
    fssm.extend((payload.len() as u64).to_le_bytes());
    fssm.extend(payload);
    let mut compressed = vec![0; zlib_rs::compress_bound(fssm.len())];
    let (packed, status) = zlib_rs::compress_slice(&mut compressed, &fssm, Default::default());
    assert_eq!(status, zlib_rs::ReturnCode::Ok);

    // The part of the code: its head, the list of what else is in it, the program.
    const LIST: usize = 24;
    const NATIVE_BLOB: usize = LIST + 24;
    let mut part = vec![0; NATIVE_BLOB];
    write_word(&mut part, 0, model);
    part[8..12].copy_from_slice(b"DXIL");
    write_word(&mut part, 12, 0x106);
    part[LIST..LIST + 4].copy_from_slice(b"XDAT");
    write_word(&mut part, LIST + 4, 1);
    write_word(&mut part, LIST + 8, 0x24);
    write_word(&mut part, LIST + 12, 0x0d); // Native code.
    write_word(&mut part, LIST + 16, NATIVE_BLOB as u32);
    write_word(&mut part, LIST + 20, (24 + packed.len()) as u32);
    part.extend(b"XBCH");
    part.extend(3_u32.to_le_bytes());
    part.extend((packed.len() as u64).to_le_bytes());
    part.extend((fssm.len() as u64).to_le_bytes());
    part.extend_from_slice(packed);
    part.resize(part.len().next_multiple_of(4), 0);
    let words = (part.len() / 4) as u32;
    write_word(&mut part, 4, words);

    let parts: Vec<([u8; 4], &[u8])> = std::iter::once((*b"DXIL", &part[..])).chain(others.iter().map(|(name, bytes)| (*name, &bytes[..]))).collect();
    let head = 32 + 4 * parts.len();
    let mut container = vec![0; head];
    container[..4].copy_from_slice(b"DXBC");
    write_word(&mut container, 20, 1); // Container version.
    write_word(&mut container, 28, parts.len() as u32);
    for (i, (name, bytes)) in parts.iter().enumerate() {
        let at = container.len() as u32;
        write_word(&mut container, 32 + 4 * i, at);
        container.extend(name);
        container.extend((bytes.len() as u32).to_le_bytes());
        container.extend(*bytes);
    }
    let size = container.len() as u32;
    write_word(&mut container, 24, size);
    container
}

/// The colour of a texture where the coordinates say, at the level the card finds by itself, in the left pixels of each four alone; none in the right.
/// The console brings the right ones to the sample too, for the coordinates' differences.
pub(in super::super) fn left_pixels_of_each_four() -> Vec<u8> {
    textured(true)
}

/// The same in every pixel.
pub(super) fn all_pixels() -> Vec<u8> {
    textured(false)
}

fn textured(left_alone: bool) -> Vec<u8> {
    const EXEC: u32 = 126;
    const VCC: u32 = 106;
    const NONE: u32 = 128;
    let s_mov = |to: u32, from: u32| 0xBE80_0000 | to << 16 | 0x03 << 8 | from;
    let v_mov = |to: u32, from: u32| 0x7E00_0000 | to << 17 | 0x01 << 9 | from;
    let interp = |half: u32, to: u32, channel: u32, weight: u32| 0x32 << 26 | to << 18 | half << 16 | channel << 8 | weight;
    let sampled = [
        interp(0, 4, 0, 0),
        interp(1, 4, 0, 1),
        interp(0, 5, 1, 0),
        interp(1, 5, 1, 1),
        // image_sample v[8:11], v[4:5], s[16:23], s[24:27], all four, of two dimensions
        0x3C << 26 | 0x20 << 18 | 0xF << 8 | 1 << 3,
        (24 >> 2) << 21 | (16 >> 2) << 16 | 8 << 8 | 4,
    ];
    let mut code = vec![
        // Whole blocks from here on, as every program with such samples begins.
        s_mov(29, EXEC),
        0xBE80_0000 | EXEC << 16 | 0x09 << 8 | EXEC,
        s_mov(1, NONE),
        // s_load_dwordx8 s[16:23], s[0:1]
        0x3D << 26 | 0x03 << 18 | 16 << 6,
        125 << 25,
        // The sampler: repeated, every level, the nearest point of the nearest level.
        s_mov(24, NONE),
        s_mov(25, 255),
        0x00FF_F000,
        s_mov(26, 255),
        1 << 26,
        s_mov(27, NONE),
        v_mov(8, NONE),
        v_mov(9, NONE),
        v_mov(10, NONE),
        v_mov(11, 242),
    ];
    if left_alone {
        code.extend([
            // v6 = x & 1; the branch is of those where it is nought.
            0x7E00_0000 | 6 << 17 | 0x07 << 9 | 256 + 2,
            0x1B << 25 | 6 << 17 | 6 << 9 | 129,
            0x7C00_0000 | 0xC2 << 17 | 6 << 9 | NONE,
            0xBE80_0000 | 28 << 16 | 0x3C << 8 | VCC,
            0xBF88_0000 | sampled.len() as u32,
        ]);
    }
    code.extend(sampled);
    if left_alone {
        code.push(0x8000_0000 | 0x10 << 23 | EXEC << 16 | 28 << 8 | EXEC); // s_or_b32 exec, exec, s28
    }
    code.extend([
        0x8000_0000 | 0x0E << 23 | EXEC << 16 | 29 << 8 | EXEC, // s_and_b32 exec, exec, s29
        0xF800_180F,
        0x0B0A_0908,
        0xBF81_0000,
    ]);
    pixel(&code, 12)
}
