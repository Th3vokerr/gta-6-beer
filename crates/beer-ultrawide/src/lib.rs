//! Ultrawide and any-resolution support, built into BEER.
//!
//! The ultrawide patches are vendored as a library instead of a drop-in `dxgi.dll`:
//! `options`, `patches`, `tiles` and `window` are its code, unchanged apart
//! from where `uw-options.ini` lives ([`sys::dll_dir`] now returns the folder
//! given to [`start`]) and the patcher skipping `beer.exe`'s own image, and [`start_at`] taking BEER's Resolution option. Its `dxgi.dll` proxy, Wine check and test pad are left
//! out.
//!
//! [`start`] reads (or creates) `uw-options.ini` in the given folder and
//! starts the in-memory patcher, which waits for the title image to be mapped.
#![allow(unsafe_code, clippy::all)]
mod options;
mod patches;
mod sys;
mod tiles;
mod window;

use std::path::PathBuf;

use sys::{SetEnvironmentVariableW, wide};

fn set_env(k: &str, v: &str) {
    unsafe { SetEnvironmentVariableW(wide(k).as_ptr(), wide(v).as_ptr()) };
}

/// What [`start`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// The resolution the title is patched for, when one is set (res_x/res_y or auto_res).
    pub res: Option<(u32, u32)>,
    /// The size the UI is laid out at (hud_scale included), when a resolution is set.
    pub ui: Option<(u32, u32)>,
    /// BEER owns the heap, alias pool and back-buffer sizes.
    pub hosted: bool,
    /// True when any memory patch was asked for (and the patcher thread started).
    pub patching: bool,
    /// The options file.
    pub ini: PathBuf,
}

/// The run's options: an explicit `custom` size alone, or the ini's; either
/// way `hosted` where BEER's own capacities cover what they would grow
/// ([`patches::host_covers`]), as they do for every size its Resolution
/// option offers.
fn resolve_options(custom: Option<(u32, u32)>, ini: impl FnOnce() -> options::Options) -> options::Options {
    let o = match custom {
        Some(res) => options::Options { res: Some(res), ..Default::default() },
        None => ini(),
    };
    options::Options { hosted: patches::host_covers(&o), ..o }
}

/// Reads `uw-options.ini` in `dir` (created there on first start) and starts
/// the patcher and the borderless watcher it asks for. `game_dir` is the
/// title's folder, for the version check (its `MicrosoftGame.Config`).
/// Call once, before the title is mapped.
pub fn start(dir: PathBuf, game_dir: Option<PathBuf>) -> Started {
    start_at(dir, game_dir, None)
}

/// [`start`] leaves the back-buffer block, the render-target heaps and the
/// page pool to BEER where its capacities cover the ini's settings
/// ([`options::Options::hosted`], BEER's change to the vendored code). With
/// an explicit `custom` size only the resolution, aspect and UI patches are
/// made, at that size: for BEER's own Resolution option asking for a size
/// the title does not list (16:10, 21:9, 32:9), all of which its capacities
/// cover.
/// `uw-options.ini` is then neither read nor made.
pub fn start_at(dir: PathBuf, game_dir: Option<PathBuf>, custom: Option<(u32, u32)>) -> Started {
    let _ = std::fs::create_dir_all(&dir);
    let _ = sys::DIR.set(dir.clone());
    if let Some(game) = game_dir
        && std::env::var_os("BEER_UW_GAME_DIR").is_none()
    {
        set_env("BEER_UW_GAME_DIR", &game.to_string_lossy());
    }
    patches::restore_exe();
    let o = resolve_options(custom, options::options);
    let ui = patches::ui_size(&o);
    if o.disable_upscaling != options::DisableUpscaling::Off {
        set_env("BEER_UW_RENDER_SCALE", "1");
    }
    // Patching only if its thread started: memory sized for patches that never come would not fit the title's own.
    let patching = patches::wanted(&o) && {
        let o2 = o.clone();
        std::thread::Builder::new()
            .name("ultrawide-patcher".into())
            .spawn(move || patches::memory_patcher(o2))
            .is_ok()
    };
    if o.borderless != options::Borderless::Off {
        let (mode, res) = (o.borderless, o.res);
        std::thread::Builder::new()
            .name("ultrawide-window".into())
            .spawn(move || window::borderless_watcher(mode, res))
            .ok();
    }
    Started { res: o.res, ui, hosted: o.hosted, patching, ini: dir.join("uw-options.ini") }
}

/// BEER: whether the patches [`start_at`] asked for are in the game, for
/// sizing memory from them: true once every patch of its list is written
/// (waiting while they are being written); otherwise false, and the
/// patcher then writes none for the rest of the run (no late patch to a
/// size the host has already gone without). Call once the game image is
/// loaded, before what depends on the answer.
pub fn settle() -> bool {
    patches::GATE.settle()
}

/// The size the UI is laid out at for a `res` output with the default
/// `hud_scale` (4K proportions: at least 3840x2160 in both directions, so
/// 3840x2400 at 16:10), which the Series S UI plane's target is sized to:
/// BEER's back-buffer budget for a [`start_at`] `hosted` run makes room for it.
pub fn ui_size(res: (u32, u32)) -> (u32, u32) {
    let o = options::Options {
        res: Some(res),
        ..Default::default()
    };
    patches::ui_size(&o).unwrap_or(res)
}

#[cfg(test)]
mod tests {
    use super::{options, patches, resolve_options};

    #[test]
    fn toggle_path_is_hosted_while_preserving_ini_options() {
        let ini_opts = options::Options {
            res: Some((3440, 1440)),
            fov: Some(1.15),
            hud_scale: Some(0.8),
            loading_fill: true,
            hosted: false,
            ..Default::default()
        };
        let resolved = resolve_options(None, || ini_opts);
        assert!(resolved.hosted);
        assert_eq!(resolved.res, Some((3440, 1440)));
        assert_eq!(resolved.fov, Some(1.15));
        assert_eq!(resolved.hud_scale, Some(0.8));
        assert!(resolved.loading_fill);
        assert_eq!(patches::ui_size(&resolved), Some((6450, 2700)));
    }

    #[test]
    fn oversized_ui_keeps_the_patches_pools_and_scale() {
        let resolved = resolve_options(None, || options::Options {
            res: Some((5120, 2160)),
            hud_scale: Some(0.8),
            ..Default::default()
        });
        assert!(!resolved.hosted);
        assert_eq!(patches::ui_size(&resolved), Some((6400, 2700)));
    }

    #[test]
    fn explicit_hosted_size_ignores_ini_options() {
        let mut called = false;
        let resolved = resolve_options(Some((2560, 1600)), || {
            called = true;
            options::Options { res: Some((3440, 1440)), ..Default::default() }
        });
        assert!(!called);
        assert!(resolved.hosted);
        assert_eq!(resolved.res, Some((2560, 1600)));
        assert_eq!(resolved.hud_scale, None);
        assert_eq!(patches::ui_size(&resolved), Some((3840, 2400)));
    }

    #[test]
    fn every_wide_size_of_the_resolution_option_is_hosted() {
        for (res, ui) in [
            ((2560, 1080), (5120, 2160)),
            ((3440, 1440), (5160, 2160)),
            ((3840, 1080), (7680, 2160)),
            ((3840, 1600), (5184, 2160)),
            ((5120, 1440), (7680, 2160)),
            ((5120, 2160), (5120, 2160)),
        ] {
            let resolved = resolve_options(Some(res), || unreachable!());
            assert!(resolved.hosted, "{res:?}");
            assert_eq!(patches::ui_size(&resolved), Some(ui), "{res:?}");
        }
        // A size past BEER's own capacities would keep the patches' pools.
        assert!(!resolve_options(Some((7680, 2160)), || unreachable!()).hosted);
    }
}
