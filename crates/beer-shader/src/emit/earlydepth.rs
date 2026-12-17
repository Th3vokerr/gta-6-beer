//! `BEER_FORCE_EARLY_DEPTH=1` (off by default): pixel programs the console
//! runs with its depth test after the program are told to the host to test
//! before it (DXIL ShaderFlags ForceEarlyDepthStencil, what HLSL's
//! `[earlydepthstencil]` sets), when nothing the program does can change the
//! test's outcome or leave a trace for pixels the test rejects:
//!
//! - it exports no depth, stencil value or coverage mask (console
//!   `DB_SHADER_CONTROL` bits 0 to 2 and 8, and no such output);
//! - the console is told it kills no pixel (`KILL_ENABLE`, bit 6), and the
//!   translation calls no `discard` (a lane leaving without its export, the
//!   loop limit's exit);
//! - the console is told alpha-to-mask is off for it
//!   (`ALPHA_TO_MASK_DISABLE`, bit 11): alpha-to-coverage turns the
//!   program's alpha into coverage, which the test would have to wait for.
//!   The host pipeline's own setting is not known when a program is
//!   translated, so a program that does not rule it out is left alone;
//! - the translation stores nothing through views and makes no atomic
//!   (stores of pixels the test rejects would stay).
//!
//! Programs the console already runs early keep that
//! (`lower.rs` `early_depth`). What changes: the card may skip shading a
//! pixel hidden behind what is drawn, where its driver could not prove that
//! on its own. The output of the translation changes, so the switch is part
//! of the shader cache's key while it is on (`beer-gpu` `shader_cache`); unset,
//! the key and every translation are as before.

use crate::native::StageIo;

use super::container::SigElement;

/// Whether `BEER_FORCE_EARLY_DEPTH=1` is set (read once; `beer-gpu`'s
/// shader cache says so in the log when it keys translations by it).
pub fn force_early_depth() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("BEER_FORCE_EARLY_DEPTH").is_ok_and(|v| v.trim() == "1"))
}

/// What the console says of a pixel program (`io`, its outputs `outputs`)
/// allows its depth test before it: no depth, stencil or coverage export,
/// no kill, alpha-to-mask off. What the translation does is checked at its
/// end ([`translation_allows`]).
pub(crate) fn console_allows(io: &StageIo, outputs: &[SigElement]) -> bool {
    let StageIo::Ps { db_shader_control, .. } = io else {
        return false;
    };
    allows_control(*db_shader_control) && !outputs.iter().any(|o| matches!(o.kind, 14 | 17 | 18 | 19 | 20))
}

/// [`console_allows`]' look at `DB_SHADER_CONTROL`.
fn allows_control(control: u32) -> bool {
    // Z_EXPORT_ENABLE, STENCIL_TEST_VAL_EXPORT_ENABLE,
    // STENCIL_OP_VAL_EXPORT_ENABLE, MASK_EXPORT_ENABLE.
    const EXPORTS: u32 = 0b111 | 1 << 8;
    const KILL_ENABLE: u32 = 1 << 6;
    const ALPHA_TO_MASK_DISABLE: u32 = 1 << 11;
    control & (EXPORTS | KILL_ENABLE) == 0 && control & ALPHA_TO_MASK_DISABLE != 0
}

/// Whether a translation that calls none of the functions `declared` (by
/// name) allows its depth test before it: no `discard`, no store through a
/// view, no atomic. A function is declared at its first call, so one left
/// declared after the clean-up removed its calls keeps the program as it
/// was.
pub(crate) fn translation_allows<'a>(mut declared: impl Iterator<Item = &'a str>) -> bool {
    !declared.any(|name| {
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        name.starts_with("discard")
            || name.starts_with("atomic")
            || name.contains("Store")
            || name.starts_with("writeSamplerFeedback")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_programs_without_exports_kills_or_alpha_to_mask_qualify() {
        const ALPHA_OFF: u32 = 1 << 11;
        assert!(allows_control(ALPHA_OFF));
        assert!(allows_control(ALPHA_OFF | 1 << 12), "already early on the console");
        assert!(!allows_control(0), "alpha-to-mask not ruled out");
        assert!(!allows_control(ALPHA_OFF | 1), "depth export");
        assert!(!allows_control(ALPHA_OFF | 1 << 1));
        assert!(!allows_control(ALPHA_OFF | 1 << 2));
        assert!(!allows_control(ALPHA_OFF | 1 << 6), "kill");
        assert!(!allows_control(ALPHA_OFF | 1 << 8), "coverage export");
    }

    #[test]
    fn a_discard_a_store_or_an_atomic_rules_it_out() {
        let ok = ["dx.op.loadInput.f32", "dx.op.storeOutput.f32", "dx.op.sample.f32", "dx.op.createHandle"];
        // `storeOutput` writes the program's own outputs, not a view.
        assert!(translation_allows(ok.into_iter()));
        for bad in [
            "dx.op.discard",
            "dx.op.rawBufferStore.i32",
            "dx.op.bufferStore.f32",
            "dx.op.textureStore.f32",
            "dx.op.textureStoreSample.f32",
            "dx.op.atomicBinOp.i32",
            "dx.op.atomicCompareExchange.i32",
        ] {
            assert!(!translation_allows(ok.into_iter().chain([bad])), "{bad}");
        }
    }
}
