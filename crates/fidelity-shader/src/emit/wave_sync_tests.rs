//! What `LARP_WAVE_SYNC` leaves of the group barriers of whole console wave64 programs in host
//! waves of 32, and that they give each thread the same as before: every program is run on the
//! CPU (`bitcode::exec`), its threads in random orders and dealt to the host waves at random,
//! where two host waves that access a dword with no barrier between them are an error.

use super::bitcode::exec::Ran;
use super::shader::GROUPS;
use super::{HostShader, TEST_WAVE_SYNC, lower};
use crate::dxbc::Container;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{ShaderError, io, ir, resource, structure};

const VCC: u32 = 106;
const EXEC: u32 = 126;
const S_ENDPGM: u32 = 0xBF81_0000;
const S_BARRIER: u32 = 0xBF8A_0000;
/// The operand of `v<n>` in a source that also takes scalars.
const fn v(n: u32) -> u32 {
    256 + n
}
/// The inline constant `n` (0..=64).
const fn k(n: u32) -> u32 {
    128 + n
}

const fn sop1(op: u32, dst: u32, src: u32) -> u32 {
    0xBE80_0000 | dst << 16 | op << 8 | src
}
const fn sop2(op: u32, dst: u32, a: u32, b: u32) -> u32 {
    0x8000_0000 | op << 23 | dst << 16 | b << 8 | a
}
const fn sopc(op: u32, a: u32, b: u32) -> u32 {
    0xBF00_0000 | op << 16 | b << 8 | a
}
const fn sopp(op: u32, imm: i32) -> u32 {
    0xBF80_0000 | op << 16 | imm as u32 & 0xFFFF
}
const fn vop1(op: u32, dst: u32, src: u32) -> u32 {
    0x7E00_0000 | dst << 17 | op << 9 | src
}
const fn vop2(op: u32, dst: u32, a: u32, vb: u32) -> u32 {
    op << 25 | dst << 17 | vb << 9 | a
}
const fn vopc(op: u32, a: u32, vb: u32) -> u32 {
    0x7C00_0000 | op << 17 | vb << 9 | a
}
const fn vop3(op: u32, dst: u32, a: u32, b: u32) -> [u32; 2] {
    [0xD400_0000 | op << 16 | dst, b << 9 | a]
}
/// DS `op`: of the dword `at` bytes past the address in `v<addr>`.
const fn ds(op: u32, dst: u32, addr: u32, data: u32, at: u32) -> [u32; 2] {
    [0xD800_0000 | op << 18 | at, dst << 24 | data << 8 | addr]
}
const DS_ADD: u32 = 0x00;
const DS_WRITE: u32 = 0x0D;
const DS_READ: u32 = 0x36;

const fn s_mov(dst: u32, src: u32) -> u32 {
    sop1(0x03, dst, src)
}
const fn v_mov(dst: u32, src: u32) -> u32 {
    vop1(0x01, dst, src)
}
/// `s<dst> = v<src>` of the first lane EXEC holds.
const fn first_lane(dst: u32, src: u32) -> u32 {
    vop1(0x02, dst, v(src))
}
const fn v_add(dst: u32, a: u32, vb: u32) -> u32 {
    vop2(0x25, dst, a, vb)
}
const fn v_shl2(dst: u32, src: u32) -> u32 {
    vop2(0x1A, dst, k(2), src) // v_lshlrev_b32
}
const fn v_xor(dst: u32, a: u32, vb: u32) -> u32 {
    vop2(0x1D, dst, a, vb)
}
/// EXEC narrowed to the lanes from `n` on, what it was kept in `s[to]`.
const fn from_lane(n: u32, to: u32) -> [u32; 2] {
    // v_cmp_le_u32 vcc, n, v0; s_and_saveexec_b64
    [vopc(0xC3, k(n), 0), sop1(0x24, to, VCC)]
}
const fn s_restore(from: u32) -> u32 {
    sop1(0x04, EXEC, from) // s_mov_b64 exec
}
/// `buffer_store_dword v<data>, off, s[8:11], 0`.
const fn store(data: u32) -> [u32; 2] {
    [0xE070_0000, 0x8002_0000 | data << 8]
}
/// `buffer_load_dword v<dst>, off, s[8:11], 0`.
const fn load(dst: u32) -> [u32; 2] {
    [0xE030_0000, 0x8002_0000 | dst << 8]
}

/// A compute program from its code: v0 the thread's index, `s[8:11]` a buffer it may write.
/// It ends with stores of v0 and v1.
fn program(body: &[&[u32]], threads: u32) -> NativeProgram {
    let mut words = vec![
        s_mov(5, k(0)),
        0x3D << 26 | 2 << 18 | 8 << 6 | 4 >> 1,
        125 << 25,
    ];
    words.extend(body.iter().copied().flatten());
    words.extend(store(0));
    words.extend(store(1));
    words.push(S_ENDPGM);
    let param = |root, sgprs, user_data, slot| RootParam {
        root,
        table_offset_dwords: 0,
        sgprs,
        base_register: 0,
        user_data,
        slot,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 24,
        layout: vec![
            param(RootType::Constants, 4, 0, 0),
            param(RootType::Table, 1, 4, 1),
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        // (2 KiB of group memory)
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1 | 4 << 15,
            threads: [threads, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn emitted(native: &NativeProgram) -> Result<HostShader, ShaderError> {
    let p = ir::build(&native.code, native.wave64, native.vgprs)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, native)?;
    let c = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };
    super::emit(&c, native, &p, &st, &io, &res)
}

/// `native` on a host of 32-lane waves (`wave32`) with the switch `on` or off.
fn translated(native: &NativeProgram, wave32: bool, on: bool) -> HostShader {
    let was = (
        lower::TEST_HOST_WAVE32.replace(Some(wave32)),
        TEST_WAVE_SYNC.replace(Some(on)),
    );
    let r = emitted(native);
    lower::TEST_HOST_WAVE32.set(was.0);
    TEST_WAVE_SYNC.set(was.1);
    r.unwrap_or_else(|e| panic!("{e:?}"))
}

/// The runs of a group of `native` with the switch `on` or off.
fn runs(native: &NativeProgram, on: bool) -> Vec<Ran> {
    let how: Vec<(u32, u64)> = (0..8).map(|seed| (32, seed)).collect();
    GROUPS.set(Some((how, Vec::new())));
    translated(native, true, on);
    let (_, ran) = GROUPS.take().expect("the runs asked for");
    ran.into_iter()
        .map(|r| r.unwrap_or_else(|e| panic!("on={on}: {e}")))
        .collect()
}

/// Runs the program both ways: the last a thread stores are its index and `gives(index)`, and it
/// passes `off` group barriers without the switch and `on` with it.
fn check(body: &[&[u32]], threads: u32, off: u32, on: u32, gives: impl Fn(u32) -> u32) {
    let native = program(body, threads);
    for (switch, meets) in [(false, off), (true, on)] {
        for ran in runs(&native, switch) {
            let last = |s: Vec<u32>| s[s.len() - 2..].to_vec();
            let mut stored: Vec<Vec<u32>> = ran.stored.into_iter().map(last).collect();
            stored.sort();
            let should: Vec<Vec<u32>> = (0..threads).map(|t| vec![t, gives(t)]).collect();
            assert_eq!(stored, should, "on={switch}");
            assert_eq!(ran.meets, meets, "group barriers, on={switch}");
        }
    }
}

/// `v15 = lane` (`v_mbcnt_lo_u32_b32`, `v_mbcnt_hi_u32_b32` of a full mask): what makes the two
/// host waves of a console wave ask each other.
const LANE: [u32; 4] = {
    let ([a, b], [c, d]) = (vop3(0x365, 15, 193, 128), vop3(0x366, 15, 193, 256 + 15));
    [a, b, c, d]
};

/// `s<dst>`: `v<src>` of the first lane from `n` on.
fn first_from(n: u32, dst: u32, src: u32) -> [u32; 4] {
    let [cmp, save] = from_lane(n, 20);
    [cmp, save, first_lane(dst, src), s_restore(20)]
}

#[test]
fn a_first_lane_read_under_a_mask_is_one_exchange() {
    for n in [0, 5, 31, 32, 37, 63] {
        let read = first_from(n, 22, 6);
        // (one barrier is that of the counter of host waves)
        check(
            &[&LANE, &[v_add(6, k(3), 0)], &read, &[v_mov(1, 22)]],
            64,
            5,
            2,
            |_| n + 3,
        );
    }
}

#[test]
fn exchanges_one_after_the_other_share_their_meetings() {
    // three first-lane reads: without the switch two exchanges each, of two meetings each
    let (a, b, c) = (
        first_from(5, 22, 6),
        first_from(37, 23, 6),
        first_from(50, 24, 0),
    );
    let sum = [sop2(0, 25, 22, 23), sop2(0, 25, 25, 24), v_mov(1, 25)];
    check(
        &[&LANE, &[v_add(6, k(3), 0)], &a, &b, &c, &sum],
        64,
        13,
        4,
        |_| 5 + 3 + 37 + 3 + 50,
    );
}

#[test]
fn a_lane_read_leaves_out_the_meeting_behind_it() {
    let read = |lane: u32, to: u32| vop3(0x360, to, v(6), k(lane)); // v_readlane_b32
    let (a, b) = (read(40, 22), read(7, 23));
    let sum = [sop2(0, 25, 22, 23), v_mov(1, 25)];
    check(
        &[&[v_add(6, k(3), 0)], &a, &[v_mov(1, 22)]],
        64,
        3,
        2,
        |_| 43,
    );
    check(&[&[v_add(6, k(3), 0)], &a, &b, &sum], 64, 5, 3, |_| 43 + 10);
}

#[test]
fn a_mask_read_as_a_number_leaves_out_the_meeting_behind_it() {
    // v_cmp_gt_u32 vcc, 40, v0; s22 = the low word, s23 = bits of both (s_bcnt1_i32_b64)
    let body = [vopc(0xC4, k(40), 0), sop1(0x10, 23, VCC), v_mov(1, 23)];
    check(&[&body], 64, 3, 2, |_| 40);
}

#[test]
fn an_exchange_and_the_meeting_of_an_lds_access_behind_it_are_one() {
    // lds[v0] = s22 + v0; v1 = lds[63 - v0]
    let read = first_from(33, 22, 0);
    let write = [
        &[v_shl2(8, 0), v_add(9, 22, 0)][..],
        &ds(DS_WRITE, 0, 8, 9, 0),
    ]
    .concat();
    let mirror = [
        &[v_xor(10, k(63), 0), v_shl2(10, 10)][..],
        &ds(DS_READ, 1, 10, 0, 0),
    ]
    .concat();
    let gives = |t: u32| 33 + 63 - t;
    // (v0 is below 64, so the write is not to the exchange's dwords, which lie past the
    // program's: the meeting before it goes too)
    check(&[&LANE, &read, &write, &mirror], 64, 7, 3, gives);
    // the console's own barrier between the two takes the place of one
    check(
        &[&LANE, &read, &write, &[S_BARRIER], &mirror],
        64,
        7,
        3,
        gives,
    );
    // an address no one knows: it may be the exchange's
    let far = [
        &[v_shl2(8, 0), v_add(8, 28, 8), v_add(9, 22, 0)][..],
        &ds(DS_WRITE, 0, 8, 9, 0),
    ]
    .concat();
    check(
        &[&LANE, &[s_mov(28, 0)], &read, &far, &mirror],
        64,
        7,
        4,
        gives,
    );
}

#[test]
fn equal_writes_of_group_memory_need_no_order_among_them() {
    let clear = |at: u32, data: u32| ds(DS_WRITE, 0, 8, data, at);
    let add = |at: u32| ds(DS_ADD, 0, 8, 7, at);
    let start = [
        v_shl2(8, 0),
        v_mov(5, k(9)),
        v_mov(7, k(2)),
        v_mov(11, k(0)),
    ];
    let end = [
        &ds(DS_READ, 12, 8, 0, 64)[..],
        &ds(DS_READ, 1, 11, 0, 256),
        &[v_add(1, v(12), 1)],
    ]
    .concat();
    // lds[v0..v0 + 64] = 9 in three writes, one meeting; every thread adds 2 to lds[64 + v0]
    // twice, one meeting (dwords 0..80 are 9, the reads are of dword 16 + v0 and of dword 64)
    let body = [
        &start[..],
        &clear(0, 5),
        &clear(64, 5),
        &clear(256, 5),
        &end,
    ]
    .concat();
    check(&[&LANE, &body], 64, 5, 2, |_| 18);
    let body = [
        &start[..],
        &clear(0, 5),
        &clear(256, 5),
        &add(256),
        &add(256),
        &end,
    ]
    .concat();
    check(
        &[&LANE, &body],
        64,
        6,
        3,
        |t| if t < 48 { 9 } else { 13 } + 13,
    );
}

#[test]
fn a_value_every_lane_holds_asks_no_one() {
    // (the one barrier is that of the counter of host waves)
    let body = [
        v_mov(6, k(17)),
        v_add(6, k(4), 6),
        first_lane(22, 6),
        v_mov(1, 22),
    ];
    check(&[&LANE, &body], 64, 1, 1, |_| 21);
    // of a value the lanes hold differently, the first lane's
    let body = [v_add(6, k(4), 0), first_lane(22, 6), v_mov(1, 22)];
    check(&[&LANE, &body], 64, 3, 2, |_| 4);
}

/// `v6` = the round of a loop a lane leaves in, after `v0 & 3` more: 1, 2, 3, 4, 1, …
fn own_rounds() -> Vec<u32> {
    vec![
        vop2(0x1B, 7, k(3), 0), // v_and_b32
        v_add(7, k(1), 7),
        s_mov(30, k(0)),
        sop2(0, 30, 30, k(1)), // the loop: s_add_u32
        v_mov(6, 30),
        v_add(7, 193, 7), // (193: -1)
        vopc(0xC2, k(0), 7), // v_cmp_eq_u32 vcc
        sop2(0x15, EXEC, EXEC, VCC), // s_andn2_b64
        sopp(9, -6), // s_cbranch_execnz
        s_mov_all(),
    ]
}
/// `s_mov_b64 exec, -1`.
const fn s_mov_all() -> u32 {
    sop1(0x04, EXEC, 193)
}

#[test]
fn a_scalar_the_lanes_left_a_loop_or_a_branch_with_is_not_every_lanes() {
    assert_eq!(own_rounds()[7], 0x8AFE_6A7E);
    // of the round each lane left in, the first lane's
    let first = [first_lane(22, 6), v_mov(1, 22)];
    check(&[&LANE, &own_rounds(), &first], 64, 1, 1, |_| 1);
    // s31 = 0; if v0 is even { s31 = 1 }; of v6 = s31, the first lane's
    let branch = [
        s_mov(31, k(0)),
        vop2(0x1B, 7, k(1), 0),
        vopc(0xC2, k(0), 7),
        sop1(0x24, 20, VCC), // s_and_saveexec_b64
        sopp(8, 1),          // s_cbranch_execz
        s_mov(31, k(1)),
        s_restore(20),
        v_mov(6, 31),
    ];
    check(&[&LANE, &branch, &first], 64, 1, 1, |_| 1);
    // a branch on it: all threads or none pass the barriers behind it
    let behind = |body: &[u32]| {
        let cond = [first_lane(22, 6), v_mov(1, k(0)), sopc(0x06, 22, k(1))]; // s_cmp_eq_u32
        [&cond[..], &[sopp(4, body.len() as i32)], body].concat() // s_cbranch_scc0
    };
    let read = behind(&[&first_from(37, 23, 0)[..], &[v_mov(1, 23)]].concat());
    check(&[&LANE, &own_rounds(), &read], 64, 5, 2, |_| 37);
    let through = [
        &ds(DS_WRITE, 0, 8, 0, 0)[..],
        &[S_BARRIER],
        &ds(DS_READ, 1, 10, 0, 0),
    ]
    .concat();
    let at = [v_shl2(8, 0), v_xor(10, k(63), 0), v_shl2(10, 10)];
    let body = [&LANE[..], &own_rounds(), &at, &behind(&through)];
    check(&body, 64, 3, 2, |t| 63 - t);
}

#[test]
fn a_view_stored_to_between_two_equal_writes_keeps_the_meeting() {
    // lds[v0] = 9; view[256 + v0] = v0; lds[64 + v0] = 9; v1 = view[256 + 63 - v0]
    let at = |op: u32, data: u32, addr: u32| [op | 0x1100, 0x8002_0000 | data << 8 | addr]; // offen
    let start = [v_shl2(8, 0), v_mov(5, k(9)), v_xor(10, k(63), 0), v_shl2(10, 10)];
    let body = [
        &start[..],
        &ds(DS_WRITE, 0, 8, 5, 0),
        &at(0xE070_0000, 0, 8),
        &ds(DS_WRITE, 0, 8, 5, 256),
        &at(0xE030_0000, 1, 10),
    ]
    .concat();
    check(&[&LANE, &body], 64, 3, 2, |t| 63 - t);
}

/// `body` four times round a loop on a scalar (s30, from 0).
fn four_rounds(body: &[u32]) -> Vec<u32> {
    let mut words = vec![s_mov(30, k(0))];
    words.extend(body);
    words.extend([sop2(0, 30, 30, k(1)), sopc(0x0A, 30, k(4))]); // s_cmp_lt_u32
    words.push(sopp(5, -(body.len() as i32 + 3))); // s_cbranch_scc1
    words
}

#[test]
fn a_loop_that_comes_back_to_its_bank_keeps_the_meeting_between() {
    // one exchange a round: its dwords are written again in the next, both meetings stay but
    // the two exchanges of a first-lane read are one
    let sum = sop2(0, 26, 26, 22);
    let once = four_rounds(&[&[v_add(6, 30, 0)][..], &first_from(35, 22, 6), &[sum]].concat());
    let start = [&LANE[..], &[s_mov(26, k(0))]].concat();
    let gives = |_| 4 * 35 + 6;
    check(&[&start, &once, &[v_mov(1, 26)]], 64, 17, 9, gives);
    // two a round, in turn
    let read = [
        &[v_add(6, 30, 0)][..],
        &first_from(35, 22, 6),
        &[sum],
        &first_from(3, 22, 6),
        &[sum],
    ]
    .concat();
    check(
        &[&start, &four_rounds(&read), &[v_mov(1, 26)]],
        64,
        33,
        9,
        |_| 4 * 38 + 12,
    );
}

#[test]
fn a_view_written_before_an_exchange_and_read_after_it_needs_one_meeting() {
    let read = first_from(37, 22, 0);
    let last = [v_add(1, 22, 12)];
    // (dword 16 of the view: the program ends with stores to dword 0)
    let at = |[op, of]: [u32; 2]| [op | 64, of];
    for body in [
        &[&LANE[..], &at(store(0)), &read, &at(load(12)), &last][..],
        &[&LANE, &at(load(12)), &read, &last],
    ] {
        let native = program(body, 64);
        let meets = |on| runs(&native, on).iter().map(|r| r.meets).max();
        assert_eq!((meets(false), meets(true)), (Some(5), Some(2)));
    }
}

#[test]
fn groups_of_two_console_waves_exchange_in_their_own_dwords() {
    let read = first_from(37, 22, 6);
    let sum = [&LANE[..], &[v_add(6, k(3), 0)], &read, &[v_mov(1, 22)]].concat();
    // (`from_lane` takes thread 37 on: all lanes of the second console wave)
    let gives = |t| if t < 64 { 40 } else { 67 };
    check(&[&sum], 128, 5, 2, gives);
    // each console wave has a loop counter of its own as far as the lowering knows, so no
    // meeting of the program goes (each first-lane read is still one exchange)
    let twice = [&[v_add(6, k(3), 0)][..], &read, &read].concat();
    check(
        &[&LANE, &four_rounds(&twice), &[v_mov(1, 22)]],
        128,
        33,
        17,
        gives,
    );
}

/// `many` programs of random exchanges, accesses of group memory and barriers, some round a
/// loop.
fn random_programs(many: u32) -> Vec<NativeProgram> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    let mut below = move |n: u32| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 24) as u32 % n
    };
    let mut programs = Vec::new();
    for n in 0..many {
        let mut some = |many: u32| {
            let mut words = Vec::new();
            for _ in 0..1 + below(many) {
                // (v1 gathers what the program finds, v2 is a number of each thread's own)
                let mix = v_xor(1, 22, 1);
                match below(9) {
                    0 | 1 => words.extend([&first_from(below(64), 22, 2)[..], &[mix]].concat()),
                    2 => words.extend([&vop3(0x360, 22, v(1), k(below(64)))[..], &[mix]].concat()),
                    3 => words.extend([vopc(0xC4, k(below(64)), 2), sop1(0x10, 22, VCC), mix]),
                    4 => words.push(S_BARRIER),
                    // every thread writes a dword of its own, in one of three arrays
                    5 => words.extend(ds(DS_WRITE, 0, 8, 1, 512 * below(3))),
                    6 => words.extend(ds(DS_WRITE, 0, 8, 5, 512 * below(3))),
                    7 => words.extend(ds(DS_ADD, 0, 14, 5, 512 * below(3) + 4 * below(8))),
                    _ => {
                        let read = ds(DS_READ, 12, 10 + below(2), 0, 512 * below(3));
                        words.extend([&read[..], &[v_add(1, v(12), 1)]].concat());
                    }
                }
            }
            words
        };
        let threads = if n % 4 == 3 { 128 } else { 64 };
        // v2 = 3 v0 mod 64, v8 = v0's dword, v10 and v11 = those of v0 xor 1 and 63, v14 = 0
        let start = [
            v_add(2, v(0), 0),
            v_add(2, v(2), 0),
            vop2(0x1B, 2, k(63), 2), // v_and_b32
            v_shl2(8, 0),
            v_xor(10, k(1), 0),
            v_shl2(10, 10),
            v_xor(11, k(63), 0),
            v_shl2(11, 11),
            v_mov(1, v(2)),
            v_mov(5, k(9)),
            v_mov(14, k(0)),
        ];
        let clear: Vec<u32> = (0..3)
            .flat_map(|a| ds(DS_WRITE, 0, 8, 5, 512 * a))
            .collect();
        let (a, b, c) = (some(6), some(6), some(6));
        let looped = if threads == 64 { four_rounds(&b) } else { b };
        let body: [&[u32]; 7] = [&LANE, &start, &clear, &[S_BARRIER], &a, &looped, &c];
        programs.push(program(&body, threads));
    }
    programs
}

/// Each gives every thread one result in whatever order the threads run, the same with the
/// switch as without, with no more barriers.
#[test]
fn random_programs_give_the_same_with_fewer_barriers() {
    let (mut all, mut left) = (0, 0);
    for (n, native) in random_programs(24).into_iter().enumerate() {
        let mut gives: Option<Vec<Vec<u32>>> = None;
        let mut meets = [0; 2];
        for on in [false, true] {
            for ran in runs(&native, on) {
                let mut stored = ran.stored;
                stored.sort();
                assert_eq!(
                    gives.get_or_insert_with(|| stored.clone()),
                    &stored,
                    "program {n}, on={on}"
                );
                meets[usize::from(on)] = ran.meets;
            }
        }
        assert!(meets[1] <= meets[0], "program {n}: {meets:?}");
        (all, left) = (all + meets[0], left + meets[1]);
    }
    assert!(left * 3 < all * 2, "{all} barriers, {left} with the switch");
}

#[test]
fn off_or_on_a_host_of_64_lane_waves_nothing_changes() {
    let read = first_from(37, 22, 6);
    let write = [
        &[v_shl2(8, 0), v_mov(5, k(9))][..],
        &ds(DS_WRITE, 0, 8, 5, 0),
        &ds(DS_WRITE, 0, 8, 5, 256),
    ]
    .concat();
    let native = program(&[&LANE, &read, &write, &read, &[v_mov(1, 22)]], 64);
    let off = translated(&native, true, false);
    let on = translated(&native, true, true);
    assert!(off.dxil != on.dxil);
    assert_eq!(
        translated(&native, false, false).dxil,
        translated(&native, false, true).dxil
    );
    // a console wave32 program has nothing to split
    let wave32 = NativeProgram {
        wave64: false,
        ..program(&[&[v_mov(1, k(1))]], 64)
    };
    assert_eq!(
        translated(&wave32, true, false).dxil,
        translated(&wave32, true, true).dxil
    );
}

#[test]
fn the_switch_is_on_unless_told_off() {
    assert!(super::speed::wave_sync_asked());
    assert!(crate::SWITCHES.contains(&"LARP_WAVE_SYNC"));
    let was = (
        lower::TEST_HOST_WAVE32.replace(Some(false)),
        TEST_WAVE_SYNC.replace(Some(true)),
    );
    let wide = super::wave_sync();
    lower::TEST_HOST_WAVE32.set(was.0);
    TEST_WAVE_SYNC.set(was.1);
    assert!(!wide, "on a host of 64-lane waves");
}
