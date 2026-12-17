# Beer on Linux (experimental)

Beer's launcher runs on Linux too, built on your own PC from the release's source zip. It runs `beer.exe` through Proton with [umu-launcher](https://github.com/Open-Wine-Components/umu-launcher), or through your own Wine. Direct3D 12 runs on [vkd3d-proton](https://github.com/HansKristian-Work/vkd3d-proton). You need an x86-64-v3 CPU (AVX2), a current 64-bit Vulkan driver and your own game files.

## Start

1. Install GTK 3, WebKitGTK 4.1, `xdg-utils`, Bash, curl, cabextract, umu-launcher and a recent [GE-Proton](https://github.com/GloriousEggroll/proton-ge-custom) (11-16 or later) or Proton Experimental.
2. Extract `beer-win64.zip` into a new, writable folder on a Linux filesystem, put `beer-<version>-source.zip` (shared with the same release) beside that folder, and build the launcher: `bash linux/build-launcher.sh`. It says which build tools are missing, with the install command for your distribution, then builds `./beer-launcher` into the folder (5 to 15 minutes the first time). Start it with `./beer-launcher`. Keep the launcher, `beer.exe`, `linux/` and `shader-replace/` together.
3. Open **Fix**. Every check there has a one-click button: get umu-launcher or GE-Proton, create a Wine prefix, or install the Microsoft shader compiler (downloaded from Microsoft and checked against its SHA-256).
4. Choose the game folder, use **Prepare shaders**, then **Play**.

**More -> Advanced -> Linux runner** picks Proton or Wine, and optionally the Proton folder, the Wine program and the prefix. Empty fields are found automatically: the newest GE-Proton 11-16 or later, then Proton Experimental; `wine` on your PATH; and a prefix for each runner in `~/.local/share/beer`.

With Wine, the prefix needs x64 vkd3d-proton (`d3d12.dll`, `d3d12core.dll`) and [DXVK](https://github.com/doitsujin/dxvk) (`dxgi.dll`) in `drive_c/windows/system32`, or beside `beer.exe`. Do not share one prefix between Wine and Proton.

On NVIDIA the scripts turn on NVAPI (`PROTON_ENABLE_NVAPI=1`), which DLSS, Reflex and frame generation need. Updates are manual: extract the new release's `beer-win64.zip` into a fresh folder and build the launcher again with its source zip.

## Logs

Some Proton builds lose Beer's console output. Under Proton the game's log is also written to `last-run.log` in the cache folder; each start replaces it. Set `BEER_LOG_FILE` to another absolute path to move it, or to nothing to turn it off.

## Without the launcher

```bash
bash linux/setup.sh --install-compiler
bash linux/setup.sh --check
bash linux/run.sh --prepare full "/path/to/game"
bash linux/run.sh "/path/to/game" -- --console series-s
```

Only the last command starts the game. `--print-env` shows the command and paths without starting anything. `BEER_RUNNER=wine` uses Wine; `PROTONPATH`, `WINE` and `WINEPREFIX` choose the Proton folder, the Wine program and the prefix.

## Building

In a Beer folder, `bash linux/build-launcher.sh` builds the launcher from the release's source zip (`--check` only lists what is missing). From a checkout, `bash scripts/build-linux.sh` builds it too, and given the Windows release archive (`--win64 beer-win64.zip`) packs `beer-linux-x86_64.tar.gz`.
