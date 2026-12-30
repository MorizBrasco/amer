//! The noise that fades reflections out on half-rough floors: its nine reads of the frame's number, and why they take the whole number.
use super::code_rules_for;

const PROGRAM: (usize, u64) = (16512, 0xdba2_8495_e5b3_36c0); // f0c91b4d2578f5bf

#[test]
fn every_read_of_the_frame_takes_the_whole_number() {
    let rules: Vec<_> = code_rules_for(PROGRAM.0, PROGRAM.1).collect();
    assert_eq!(
        rules.iter().map(|r| r.from).collect::<Vec<_>>(),
        [0x32ac, 0x3368, 0x3428, 0x3690, 0x374c, 0x37fc, 0x39c8, 0x3a84, 0x3b34]
    );
    for r in rules {
        assert!(r.every_host);
        assert_eq!((r.to, r.words.len()), (r.from + 4, 1), "{:#x}", r.from);
        // (the decoder reads up to an s_endpgm)
        let code = [r.words[0], 0xBF81_0000].map(u32::to_le_bytes).concat();
        let text = crate::gfx10::decode(&code).unwrap()[0].text(true);
        assert!(text.starts_with("s_mov_b32 s") && text.ends_with(", s48"), "{:#x}: {text}", r.from);
    }
}

/// The program's noise at a pixel. It adds 4 to the frame's number and takes the low byte of the sum.
fn noise(x: f32, y: f32, frame: u32) -> f32 {
    let shift = 5.588_238 * ((frame + 4) & 0xff) as f32;
    (52.982_918 * (0.067_110_56 * (x + shift) + 0.005_837_15 * (y + shift)).fract()).fract()
}

/// The largest gap, over a block of pixels, between a fade and the share of frames that pass it when one frame in `stride` is seen, as one place
/// of a jitter that long sees them: what of the noise stays on the screen.
fn worst_gap(stride: u32, read: fn(u32) -> u32) -> f32 {
    let mut worst = 0.0f32;
    for (x, y) in (0..64).flat_map(|y| (0..64).map(move |x| (x as f32 + 0.5, y as f32 + 0.5))) {
        for fade in [0.25, 0.5, 0.75] {
            let passes = (0..8).filter(|n| fade > noise(x, y, read(n * stride))).count();
            worst = worst.max((passes as f32 / 8.0 - fade).abs());
        }
    }
    worst
}

#[test]
fn the_noise_averages_to_the_fade_at_every_place_of_the_jitter() {
    for stride in [8, 16, 32] {
        let (own, whole) = (worst_gap(stride, |f| f & 7), worst_gap(stride, |f| f));
        assert!(own >= 0.75, "{stride}: {own}");
        assert!(whole <= 0.26, "{stride}: {whole}");
    }
}
