//! Retail output and camera patches adapted from VODKA's built-in VI-Ultrawide
//! (outcome, GPL-3.0-or-later). AMER sizes the separate UI plane and its pool.

use anyhow::{Context, Result, ensure};
use larp_loader::LoadedImage;

pub fn supported((width, height): (u32, u32)) -> bool {
    matches!(
        (width, height),
        (3840, 2400) | (2560, 1600) | (1920, 1200) | (1680, 1050) | (1280, 800)
    )
}

const PRESET_TABLE: usize = 0x0615_c0c0;
const SET_OUTPUT: usize = 0x0224_352b;
const ASPECT: usize = 0x0654_fc84; // the title's existing 16:10 entry
const CAMERA_GETTER: usize = 0x0073_c0d0;
const CAMERA_STUB: usize = 0x05f4_09ee;
const CAMERA_CALLS: [usize; 5] = [
    0x0417_ab11,
    0x0419_3a69,
    0x0418_aac9,
    0x0417_98aa,
    0x0416_3225,
];
const FOV_ASPECT: usize = 0x0416_3244;

fn rel(target: usize, next: usize) -> [u8; 4] {
    i32::try_from(target as i64 - next as i64)
        .expect("title RVAs fit rel32")
        .to_le_bytes()
}

fn hex(bytes: &str) -> Vec<u8> {
    (0..bytes.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&bytes[i..i + 2], 16).unwrap())
        .collect()
}

/// Force the screen-size setter to use the requested output, including when
/// the previously saved size fails the title's mode lookup.
fn output_code((width, height): (u32, u32)) -> Vec<u8> {
    const LEN: usize = 61;
    let mut code = vec![0xb8]; // mov eax, width
    code.extend(width.to_le_bytes());
    code.extend(hex("898604020000bf")); // mov [rsi+0x204],eax; mov edi,height
    code.extend(height.to_le_bytes());
    code.extend(hex("89be080200008b2d")); // mov [rsi+0x208],edi; mov ebp,[old_height]
    code.extend(rel(0x0a94_38d0, SET_OUTPUT + code.len() + 4));
    code.extend(hex("89c189fae8")); // mov ecx,eax; mov edx,edi; call set_size
    code.extend(rel(0x0247_8130, SET_OUTPUT + code.len() + 4));
    code.extend([
        0x39,
        0xfd,
        0x74,
        (LEN - (code.len() + 4)) as u8,
        0xb1,
        0x01,
        0xe8,
    ]);
    // cmp ebp,edi; je end; mov cl,1; call notify
    code.extend(rel(0x00d8_c3a0, SET_OUTPUT + code.len() + 4));
    code.extend([0xeb, (LEN - (code.len() + 2)) as u8]); // jump past padding
    code.resize(LEN, 0xcc);
    code
}

struct Patch {
    rva: usize,
    expected: Vec<u8>,
    replacement: Vec<u8>,
}

impl Patch {
    fn new(rva: usize, expected: impl Into<Vec<u8>>, replacement: impl Into<Vec<u8>>) -> Self {
        Self {
            rva,
            expected: expected.into(),
            replacement: replacement.into(),
        }
    }
}

pub fn install(image: &LoadedImage, hash: &str, output: (u32, u32)) -> Result<()> {
    ensure!(
        hash == crate::hooks::RETAIL_BUILD,
        "native 16:10 requires the Xbox Series 1.0.2.1 executable"
    );
    let (width, height) = output;
    let dimensions = [width.to_le_bytes(), height.to_le_bytes()].concat();
    let read = |rva: usize, len: usize| -> &[u8] {
        assert!(rva + len <= image.info().size_of_image as usize);
        // SAFETY: the caller owns the mapped retail image. These are readable sections.
        unsafe { std::slice::from_raw_parts((image.base() + rva) as *const u8, len) }
    };
    ensure!(
        read(ASPECT, 4) == 1.6f32.to_le_bytes(),
        "native 16:10: unexpected camera aspect table"
    );
    let mut patches = Vec::new();
    for index in 0..5 {
        let rva = PRESET_TABLE + 16 * index;
        // The table has more than one entry for some profiles. Read the size
        // from the verified retail image, leaving each row's refresh rate intact.
        let actual = read(rva, 8);
        let pixels = |b: &[u8]| {
            u64::from(u32::from_le_bytes(b[..4].try_into().unwrap()))
                * u64::from(u32::from_le_bytes(b[4..].try_into().unwrap()))
        };
        if index == 4 || pixels(actual) >= u64::from(width) * u64::from(height) {
            patches.push(Patch::new(rva, actual, dimensions.clone()));
        }
    }
    patches.push(Patch::new(SET_OUTPUT, hex("8b0d9b0370088b860402000039c1750d8b9608020000e8ea4b2300eb208bbe080200008b2d7c03700889c189fae8d34b230039fd7407b101e8388eb4fe"), output_code(output)));
    let camera_stub = [
        hex("c5fa1005"),
        rel(ASPECT, CAMERA_STUB + 8).to_vec(),
        vec![0xc3],
    ]
    .concat();
    patches.push(Patch::new(CAMERA_STUB, [0xcc; 9], camera_stub));
    for call in CAMERA_CALLS {
        patches.push(Patch::new(
            call + 1,
            rel(CAMERA_GETTER, call + 5),
            rel(CAMERA_STUB, call + 5),
        ));
    }
    patches.push(Patch::new(
        FOV_ASPECT,
        rel(0x0615_a1c0, FOV_ASPECT + 4),
        rel(ASPECT, FOV_ASPECT + 4),
    ));
    // Series S's built-in FSR 4 tables only support 1920x1080. Select the
    // title's usual temporal path here, which AMER can still replace with DLSS/FSR.
    patches.push(Patch::new(0x007e_9426, [0x0f, 0x45, 0xc1], [0x90; 3]));

    for patch in &patches {
        ensure!(
            patch.expected.len() == patch.replacement.len()
                && read(patch.rva, patch.expected.len()) == patch.expected,
            "native 16:10: unexpected bytes at title+{:#x}",
            patch.rva
        );
    }
    for patch in patches {
        // SAFETY: all locations were checked and no title thread has started.
        // A write failure aborts startup before the title can use the partial patch.
        unsafe {
            larp_loader::patch(
                image.base() + patch.rva,
                &patch.expected,
                &patch.replacement,
            )
        }
        .with_context(|| format!("native 16:10: patch at title+{:#x}", patch.rva))?;
    }
    Ok(())
}
