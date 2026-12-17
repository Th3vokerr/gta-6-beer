//! Programs whose bindings direct bindings can take out of their tables: a
//! texture and a written buffer (`int_image_load_tests::image_program`), and
//! constant and raw buffer reads at fixed places of a table. The tests of
//! `direct_tests` translate them with the switch off and on.

use super::int_image_load_tests::{emit_image_load_cs, s_load_dwordx8, s_mov_b32, vop1, vop2};
use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use crate::{io, ir, resource, structure};

const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
}

const fn s_buffer_load_dword(dst: u8, rsrc: u8, offset: u32) -> [u32; 2] {
    [0x3D << 26 | 0x08 << 18 | (dst as u32) << 6 | (rsrc as u32 >> 1), 125 << 25 | offset]
}

/// s4: the written buffer's table (s[8:11]); s6: a table whose first entry
/// is a buffer of `kind` read at bytes 16 and 52 by scalar loads.
fn table_buffer_program(kind: ResourceType) -> NativeProgram {
    let mut words = vec![s_mov_b32(5, 0x80), s_mov_b32(7, 0x80)];
    words.extend_from_slice(&s_load_dwordx4(8, 4));
    words.extend_from_slice(&s_load_dwordx4(16, 6));
    words.extend_from_slice(&s_buffer_load_dword(20, 16, 16));
    words.extend_from_slice(&s_buffer_load_dword(21, 16, 52));
    words.push(vop1(0x001, 0, 20));
    words.push(vop2(0x03, 0, 0, 21));
    words.extend_from_slice(&[0xE070_0000, 0x8002_0000]); // buffer_store_dword v0, off, s[8:11], 0
    words.push(0xBF81_0000);
    let table = |user_data, slot| RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data, slot };
    let used = |kind, user_data, slot| UsedResource { kind, root: RootType::Table, table_offset_dwords: 0, lower_bound: 0, stride: 0, dwords: 4, user_data, slot };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
            table(4, 1),
            table(6, 2),
        ],
        used: vec![used(ResourceType::Uav, 4, 1), used(kind, 6, 2)],
        io: StageIo::Cs(ComputeIo { rsrc2: 7 << 1, threads: [1, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// The lowering of `native`, as the tests of `int_image_load_tests` lower.
pub(super) fn lowered(native: &NativeProgram) -> super::Lowered {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let stage_io = io::raise(&p, native).expect("io::raise");
    super::lower(&super::Parts {
        native,
        p: &p,
        st: &st,
        io: &stage_io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lower")
}

/// The samples' programs, by name.
pub(super) fn programs() -> Vec<(&'static str, NativeProgram)> {
    vec![
        ("constant view", table_buffer_program(ResourceType::Cbv)),
        ("raw buffer", table_buffer_program(ResourceType::Srv)),
    ]
}

/// Every sample's translation, by name.
pub(super) fn samples() -> Vec<(&'static str, Vec<u8>)> {
    let mut out = vec![
        ("texture", emit_image_load_cs(&[])),
        ("texture, float to int", emit_image_load_cs(&[vop1(0x006, 0, 256 + 5)])),
        ("texture, add", emit_image_load_cs(&[vop2(0x03, 0, 3, 256 + 5)])),
        ("texture x8 table", {
            let _ = s_load_dwordx8;
            emit_image_load_cs(&[vop1(0x005, 0, 256 + 5)])
        }),
    ];
    for (name, native) in programs() {
        out.push((name, lowered(&native).dxil));
    }
    out
}

/// FNV-1a of `bytes`: a hash that stays the same across toolchains.
pub(super) fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}
