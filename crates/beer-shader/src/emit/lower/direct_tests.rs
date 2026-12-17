//! Direct bindings (`BEER_DIRECT_BINDINGS`) against the translations of
//! before: with the switch off every sample translates to the bytes it did
//! before the switch existed; with it on the samples' table bindings are
//! bound directly, and the result still validates.

use super::direct_samples::{fnv, lowered, programs, samples};
use super::{with_direct_bindings, with_promote_cbvs_disabled};

/// Length and FNV-1a of each sample's translation, taken from the
/// translator before direct bindings (this crate at the merge of the
/// translator batch, every switch at its default).
const BEFORE: &[(&str, usize, u64)] = &[
    ("texture", 2556, 0x7fe7_14e0_db27_296d),
    ("texture, float to int", 2648, 0xc0c3_2a98_09ea_42f1),
    ("texture, add", 2660, 0x3069_b01d_64a8_f371),
    ("texture x8 table", 2648, 0x69bd_779b_d7b0_a840),
    ("constant view", 2680, 0x29a0_ee4c_dab2_db0e),
    ("raw buffer", 2696, 0x6bd2_7ceb_7dff_c4d7),
];

/// Translator switches that change these samples when set: the test is
/// about the defaults, so it says nothing when one is set.
fn switches_at_defaults() -> bool {
    crate::SWITCHES.iter().all(|name| std::env::var_os(name).is_none())
}

#[test]
fn with_the_switch_off_translations_are_the_bytes_of_before() {
    if !switches_at_defaults() {
        return;
    }
    let off = with_direct_bindings(false, samples);
    assert_eq!(off.len(), BEFORE.len());
    for ((name, dxil), &(before, len, hash)) in off.iter().zip(BEFORE) {
        assert_eq!(*name, before);
        assert_eq!((dxil.len(), fnv(dxil)), (len, hash), "{name}: the translation changed with direct bindings off");
    }
    // The form refused pipelines and replacements are given is the same.
    let lean = with_direct_bindings(true, || with_promote_cbvs_disabled(samples));
    assert_eq!(lean, off);
}

#[test]
fn with_the_switch_on_table_bindings_are_bound_directly() {
    let on = with_direct_bindings(true, samples);
    let off = with_direct_bindings(false, samples);
    for ((name, a), (_, b)) in on.iter().zip(&off) {
        assert_ne!(a, b, "{name}: nothing bound directly");
    }
    for (name, native) in programs() {
        let l = with_direct_bindings(true, || lowered(&native));
        let p = &l.promoted;
        assert!(p.any(), "{name}: {p:?}");
        // The written buffer is a table UAV; the read buffer a root
        // constant view or a root view.
        assert_eq!(p.table_uavs.len(), 1, "{name}: {p:?}");
        match name {
            "constant view" => assert_eq!((p.cbvs.len(), p.srvs.len()), (1, 0), "{p:?}"),
            _ => assert_eq!((p.cbvs.len(), p.srvs.len()), (0, 1), "{p:?}"),
        }
        assert!(p.cbvs.iter().all(|c| c.0 >= crate::emit::PROMOTED_CBV_BASE), "{name}: {p:?}");
        assert!(p.srvs.iter().all(|c| c.0 >= crate::emit::PROMOTED_SRV_BASE), "{name}: {p:?}");
        let user = l.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0).next_multiple_of(4);
        let dwords = crate::emit::root_dwords_of(user, &l.root_cbvs, &l.root_srvs, &l.root_uavs, p.tables());
        assert!(dwords <= crate::emit::stage_root_cap(native.stage), "{name}: {dwords} dwords");
        let off = with_direct_bindings(false, || lowered(&native));
        assert_eq!(off.promoted, crate::emit::Promoted::default());
    }
}

#[test]
fn directly_bound_translations_validate() {
    let Ok(mut v) = crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref())
    else {
        if std::env::var_os("BEER_DXIL").is_some() {
            panic!("BEER_DXIL: no validator");
        }
        return;
    };
    for (name, mut dxil) in with_direct_bindings(true, samples) {
        v.validate(&mut dxil).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}
