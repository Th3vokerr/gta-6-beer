# Beer

**Beer: a fast compatibility layer that runs a console title natively on Windows (NVIDIA RTX).**

Beer runs the title from a copy you supply, translates its shaders to Direct3D 12 once, and drives it with DLSS, frame generation and Reflex. A launcher does the setup for you: it downloads what Beer needs, checks your PC, and starts the game with a tuned setup.

**This repository and its release ZIP contain no game files, game code, game assets, saves, caches or proprietary SDK binaries.** Supply your own copy of the title. This project is not affiliated with the title's developer or publisher.

- [Requirements](#requirements)
- [Install](#install)
- [First start, step by step](#first-start-step-by-step)
- [Default setup](#default-setup)
- [Optional extras](#optional-extras)
- [Saves: import and export](#saves-import-and-export)
- [In-game keys](#in-game-keys)
- [Performance](#performance)
- [Troubleshooting](#troubleshooting)
- [Updating and uninstalling](#updating-and-uninstalling)
- [Build from source](#build-from-source)
- [License](#license)

## Requirements

- **An NVIDIA GeForce RTX card** (20 series or newer) with a current driver. Beer is built and tested on NVIDIA only; AMD and Intel cards are not supported.
- Windows 10 or 11, 64-bit.
- A CPU with AVX2 (x86-64-v3): Intel 4th generation (Haswell) or AMD Ryzen and newer.
- About 15 GB free on the drive Beer is on, for its shader and texture caches.
- Microsoft Edge WebView2 for the launcher (part of Windows 11 and current Windows 10).
- Your own copy of the title, and its texture tables file `texpack.bin` (not included).

## Install

1. Get `beer-win64.zip` and `SHA256SUMS.txt` from where Beer was shared with you.
2. Check the download. In PowerShell, in the download folder:

   ```powershell
   Get-FileHash -Algorithm SHA256 .\beer-win64.zip
   ```

   The hash must match the line for `beer-win64.zip` in `SHA256SUMS.txt`.
3. Extract the ZIP to its own folder **outside the game folder**, for example `D:\Beer`. Keep `beer-launcher.exe` and `beer.exe` together.
4. Start `beer-launcher.exe`. The zip's `README.txt` has this setup guide in plain text, with every file and folder name.
5. Optional: on **More** (Launcher), **Desktop shortcut** puts *Beer* on the desktop with the Beer icon. **Custom icon…** uses an `.ico` file of your choice instead.

## First start, step by step

The **Home** page has a **Before you play** list. Each step has its own button; **Play** turns on when the required steps are done.

1. **Downloads.** Press **Download**. The launcher fetches only what your graphics card and settings use: always the Direct3D 12 Agility runtime and SDL3; DLSS, Ray Reconstruction and Streamline (frame generation, Reflex) for the default setup; the INT8 accelerator and the frame gen unlock only on cards that need them; FidelityFX and XeSS only if you choose them. It downloads each from its official source, checks each file against a known SHA-256, and puts it where Beer loads it. **Details** opens the **Downloads** page with each package.
2. **Game folder.** Press **Choose Folder** and pick the folder that holds the game's executable. The launcher checks the folder.
3. **Texture tables.** Beer needs `texpack.bin` to read the game's textures. **It is not included with Beer.** Press **Browse** and pick your copy once. The launcher checks it (size and checksum) and keeps a copy beside `beer.exe`. If you start `beer.exe` without it, Beer asks for the file itself. If you do not have the file, get it where you got Beer.
4. **NVIDIA shader heap.** Press **Apply** and accept the one Windows administrator prompt. This raises the driver's shader memory for `beer.exe`. Without it, the game can be reset by the driver with *device removed* errors (`0x887A0005`), mostly on 8 GB cards. The setting belongs to the file name `beer.exe`; keep that name.
5. **Input.** Choose how you play: **Keyboard & mouse**, **Xbox controller**, **PlayStation controller** or **Automatic**. It sets the button prompts in the game, and the controller choices also hide the mouse pointer. **Play** stays off until you choose. Change it later on **Controls** (How you play).
6. **Saves** (optional). Import a backup, or saves from another install. See [Saves](#saves-import-and-export).

Then press **Play**.

**Recommended settings.** The defaults below are the setup Beer is measured with, on an RTX 4070 SUPER at 1440p. On a different PC, press **Recommended** (Home, above Quick settings). It reads your graphics card, video memory, CPU threads, memory and monitor, then sets the console profile, output resolution, DLSS mode, Ray Reconstruction, draw distance, crowds, traffic, texture detail and shader build threads to match. Change anything afterwards as you like.

**The first start takes longer, once.** Beer translates the game's shaders, and then builds the pipelines the game draws with from them. Both are saved, so later starts are quick.

1. Press **Prepare Shaders** (next to Play) before the first start. It translates every shader: about 10 to 15 minutes on an 8-core CPU.
2. Press **Play** and wait at the game's menu until the progress panel (top left) is done: a few minutes on a new install, with the CPU busy. If you play before it finishes, the game freezes for a moment each time something new appears.

In the first hours the game still meets effects for the first time; each one is built once and kept, so short hitches fade out as you play.

An update that changes the shader translator repeats both steps once, and the wait at the menu is then longer (10 to 15 minutes), because everything you have met so far is built again. 0.10.0 and 0.11.0 are such updates. Keep Beer and the game on an SSD: on a hard disk both steps, and loading, are much slower.

The **Fix & update** page checks the usual causes of crashes and low frame rates (pagefile, driver, overlays, the texture tables, the shader heap) and offers a fix for each.

## Default setup

A new install starts with the setup Beer is measured with. Change anything on **Graphics**, **Controls** and **Game**, or in game with `F10`. The search box above the sidebar (`Ctrl+K`) finds any setting by name.

| Setting | Default |
|---|---|
| Console profile | Series X |
| Output resolution | 2560×1440, borderless |
| Upscaler | DLSS Quality, preset M |
| Ray Reconstruction | On |
| Frame generation | DLSS, 2× |
| NVIDIA Reflex | On |
| Frame-rate cap | 60 |
| Draw distance, crowds, traffic | 125% |
| Sharpening | 0.4 |
| Fast shader math | On |
| Shader build threads | High (three quarters of your CPU threads) |
| Input | Chosen at the first start (step 5) |
| Weather | The game's own |
| Ultimate Edition | On (turn it off on **Game** if you do not own it) |
| FPS counter (`F9`) | Top left |

**Fast shader math** (More, Advanced) lets the shader translator use faster float math. It is part of the measured setup. If you see black or sparkling pixels, turn it off; the shaders are translated again on the next start.

## Optional extras

All of these are off unless you turn them on, on the **Game** and **Controls** pages.

- **Weather** (Game). *Game's own* follows the story chapters, as the game ships. *Fix only* turns on the fixes for weather progression and the seasonal schedule (the earlier *Dynamic Weather Fix*). *Varied* brings changing weather with fair and rough spells; **Weather variety** sets how much it changes. Story missions keep their own weather.
- **Trainer menu** (Game). An in-game menu of extras, shipped in the `trainer` folder and loaded only while the toggle is on. Open it in the game with its menu key (`U` by default). Its license is in the `licenses` folder.
- **Native keyboard & mouse (TrueKeys)** (Controls). Downloads the TrueKeys mod, checks it and installs it into the game folder; turning it off removes it again. Controllers are ignored while it is on.
- **FPS counter** (Graphics, On-screen info). The corner the `F9` counter is drawn in.

## Saves: import and export

Your saves are in `%APPDATA%\app.beer.launcher\data\7952987A\saves`. On **Home** (Saves) and on **Game** (Saves):

- **Open folder** opens the saves folder in Explorer.
- **Export** writes every save into one `.zip` file wherever you choose. Keep it as a backup or take it to another PC.
- **Import** restores such a `.zip` (or a zip of a saves folder). Your current saves are kept as a backup first, never deleted.
- **Coming from another install?** On **Game** (Saves), Beer finds the saves of other installs on this PC, or press **Pick folder** to choose one.

## In-game keys

| Key | Action |
|---|---|
| `F10` | Settings menu, including live controls; **Exit game** is the top row (press A / Enter twice). On a controller: **View + Menu** together |
| `F9` | Performance overlay (frame rate, frame time, video memory) |
| `F7` | First-person view |
| `F8` | Vehicle camera auto-center: auto, off, on |
| `F6` | Lock or free the mouse cursor |
| `F5` | Switch between keyboard driving and on-foot controls |
| `[` and `]` | Aim sensitivity |
| `Alt+Enter` | Borderless or windowed |

Mouse and keyboard work out of the box; the keys are in `bindings.ini` and on **Controls**. **Key style** (Controls, or `F10`) picks how they work:

- **Smart** (the default): keys know where you are, so W and S are gas and brake in a car, Space is the handbrake, Q and E turn an aircraft. They are laid out for the game's **Classic** controller scheme: choose Classic in the game's settings.
- **Simple**: every key presses one pad button, everywhere, so any controller scheme in the game's settings works. The starting keys are Enter or Space for A, Backspace for B, `X` and `Y`, Q and E for the bumpers, the right and left mouse buttons (or Z and C) for the triggers, F or Shift and H or the middle mouse button for the stick clicks, Esc for Menu, Tab for View, the arrow keys for the D-pad, WASD to move and the mouse (or IJKL) to look. Each style keeps its own keys.

Other notes:

- **Confirm in menus** (Smart style, Menus & D-Pad): a key added there only confirms while a game menu or the map is open. Add Space and it confirms in menus and still only jumps in the world. It needs **Menu & Map Mouse Cursor** on.
- On **Controls**, a key that is bound to two actions read at the same time is marked; one press would do both. Keys shared on purpose (Space is Jump on foot and Handbrake in a car) are not marked.
- A rebind in `F10` replaces the first key of an action and keeps the others (`Shift, Enter` rebound to `X` becomes `X, Enter`). `Delete` clears the action.
- A line in `bindings.ini` that Beer cannot read is skipped and named in the log; every other key still works.

## Performance

Measured on an **RTX 4070 SUPER 12 GB** with a **Ryzen 7 7800X3D**, Windows 11, output 2560×1440, with the default setup above (DLSS Quality, Ray Reconstruction, frame generation 2×, Reflex, the game's 30 cap). A 10-minute session in the open city, after loading, sampled every 5 seconds:

| Measure | Result |
|---|---|
| Game frame rate, median | 29.6 fps (cap 30) |
| Game frame rate, mean | 28.8 fps |
| Lowest 5% of samples | 25.8 fps or more |
| Presented with frame generation | about 60 fps |
| Driver resets | none |

Frame rates depend on the GPU clock, the driver, the scene and the settings; overlays and capture tools cost frames. Compare runs at the same clocks.

## Troubleshooting

- **The game closes with *device removed* or `0x887A0005`.** Apply the NVIDIA shader heap (Home, step 4, or Fix & update). Keep the file name `beer.exe`. Update the NVIDIA driver.
- **Texture tables missing or wrong.** Press **Browse** on the Texture tables step and pick the right `texpack.bin`. A file that does not match is refused.
- **Black or sparkling pixels.** Turn off **Fast shader math** (More, Advanced) and start again.
- **Low or uneven frame rate, or freezes of a few seconds.** The first start builds shaders and pipelines (see [First start](#first-start-step-by-step)): wait at the menu until the progress panel is done. Close overlays and recorders, check that the GPU is not power or temperature limited, and look at the **Fix & update** page.
- **The mouse pointer stays visible with a controller.** Choose **Xbox controller** or **PlayStation controller** under Input (Home, step 5, or Controls).
- **The game looks too big or too small for your screen.** Press **Recommended**, or set **Resolution** on Home (Quick settings).
- **Ultrawide monitor.** Pick your size under **Resolution** (for example 3440×1440 · 21:9), or turn on **Ultrawide** (Graphics, Display) to use the monitor's own size.
- **Logs.** **More, Game log** shows the current run's log; older logs are in `%APPDATA%\app.beer.launcher\logs`.

To report a problem, press **Save logs** on **More** (Launcher, Help) and choose where to save. It writes one `.zip` with the latest logs, your graphics card, driver, Windows version and game settings; your Windows user name and PC name are left out. Send that file with your report to whoever shared Beer with you.

## Updating and uninstalling

- **Update:** extract the new ZIP over the old folder. Your saves, settings and caches are kept. The launcher does not check for updates itself.
- **Uninstall:** delete the Beer folder. Your saves, settings and caches are in `%APPDATA%\app.beer.launcher`; delete that folder too to remove everything (export your saves first).

To keep the launcher's own settings beside the program instead of `%APPDATA%`, create an empty file named `beer-portable.txt` next to `beer-launcher.exe` before the first start.

## Build from source

Each release has `beer-<version>-source.zip` beside the program zip: the exact source of that build.

You need Rust through rustup (the toolchain is pinned in `rust-toolchain.toml`), Visual Studio Build Tools with the C++ x64 workload and the Windows SDK, an x64 DirectX Shader Compiler (`dxc`, set `DXC` to pick one), Node.js 24 with pnpm (through `corepack`) and WebView2.

```powershell
.\scripts\check.ps1                       # tests: runtime and launcher
.\scripts\build-release.ps1 -SkipInstaller
```

The release script builds `beer.exe` (fat LTO, one codegen unit, `x86-64-v3`) and `beer-launcher.exe`, bundles them with the replacement shaders, and writes the portable folder, `beer-win64.zip` and `SHA256SUMS.txt` under `dist\`. It refuses a checkout with uncommitted changes (`-AllowDirty` for a local test build). Keep a separate Cargo target folder for each checkout.

The texture tables file is never part of the source or the release. Tests that need it read `BEER_TEXPACK` (or a `texpack.bin` in the checkout, which `.gitignore` excludes) and are skipped without it.

## License

Beer is free software under the **GNU General Public License, version 3 or later** (`LICENSE`), without any warranty. It is a modified version of earlier work under the same license, changed in December 2026. Third-party components keep their own licenses; their texts are in `licenses/` and in each downloaded package's folder.
