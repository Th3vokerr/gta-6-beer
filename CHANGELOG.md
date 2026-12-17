# Changelog

## 0.12.0

A bigger release: a setup that fits Beer to your PC, more control over your saves and versions, smoother play on 6 and 8 GB cards, and first steps for Radeon, Intel and Linux players.

**Setup for your PC.** A new install opens on a short setup before the launcher. It reads your graphics card, video memory, processor, memory, displays and the game's drive, asks for your output resolution, the console profile (Series S, or Series X with about 12 GB of video memory; Beer's pick is preselected), which frame rate you want to hold (30, 40 or 60) and whether you want frame generation, and then sets every setting for your PC: the upscaler and its mode, the best DLSS preset and model for your card, Ray Reconstruction, textures, reflections, the texture cache (more on cards with more video memory), the recording threads and the rest. The picks start from the PC Beer's defaults are measured on and aim to give you the same balance of frame rate and picture on yours: a faster card keeps the detail and gets more frames, a slower one steps the upscaler down first. On a PC with more than one display you pick the one the game opens on. Your current settings stay unless you choose the new ones.

**Radeon, Intel and Linux (experimental).** Radeon cards now get FSR for upscaling and frame generation (FSR 4 on RX 9000, 7000 and 6000 with a recent AMD driver), their own settings in the setup, and engine rules that are known to keep Radeon cards out of trouble: a crash inside AMD's shader compiler now skips that one effect instead of closing the game, and the glass effect that can hang RX 6000 and RX 9000 cards is drawn without its extra pass. Intel Arc cards get XeSS, and Intel processors with performance and efficiency cores keep the game on the performance cores. On Linux, the release now includes a script that builds the launcher for you from the source zip; under Wine or Proton on an NVIDIA card, Beer avoids the memory settings that ended runs there. None of this is tested on our side yet, so please send your logs and tell us how it runs. NVIDIA cards on Windows run exactly as before.

**Versions.** The launcher keeps 0.10.0, 0.11.2 and 0.12.0 side by side under More, **Beer versions**: one button installs and switches, and your settings and saves are backed up before every switch. Shader caches are never deleted.

**Saves.** Backups now have their own list with Restore under Game, **Saves**, and Beer makes one by itself before every import, restore, switch or update. Saves are written in the background in the right order, so saving no longer causes a hitch, and everything is written before the game closes.

**Shaders.** When a setting you change would start a new shader cache, the launcher asks first and lets you keep the change or go back. The release lists the checksums of its replacement shaders, and the launcher says clearly if one is missing or broken instead of the game showing glitches.

**Rain.** Free-roam rain now falls. On this game build the rain weather was dry; Beer's rain fix is on by default and works with all three weather choices. Missions and cutscenes keep their own weather. It can be switched off live in F10.

**Controls.** Each controller stick has its own sensitivity and curve (menus are unchanged). The mouse wheel zooms through a scope and the binoculars. A short key press during a stutter is no longer lost. Vibration at 0 now silences rumble, trigger effects and the DualSense's haptics.

**Picture and camera.** A first-person field of view slider from 70 to 120. The game's photo mode capture saves a full-size PNG in a `screenshots` folder (HDR is converted); the **Photos** row under Game, Saves opens it. The game's own color tint is the default again, under the clearer name **Game's color tint**.

**F9 and F10.** F9's panel can be sized from 75% to 200%. A new **Limiter** line tells you what holds your frames back (the card, the processor, video memory or your FPS cap), and Beer warns when video memory, RAM or the page file runs low. With DLSS 5 on, F9 also shows the card's temperature and power and the processor's temperature, and turning DLSS 5 on warns about the heat.

**Memory on 6 and 8 GB cards.** Video memory the game no longer uses is given back sooner: streamed geometry, copies, scratch space and ray-tracing tables are freed when idle, and cards under 10 GB use smaller memory blocks. Long sessions on small cards stay steadier.

**Fixes.** The 5-second log lines (submit ahead, view pass, barriers) read about five times too high and are now correct. The first frame in the world no longer stands for seconds while the NVIDIA driver opens its shader cache: that now happens on the loading screen. Ultrawide works with a full native 1440p picture. Views the game asks for again get a second chance, and DirectStorage recovers when Windows runs short of system resources.

## 0.11.2

Fixes from a full check of 0.11.1, and one new switch.

**Color filter.** The game lays a warm yellow-green tint over the picture. The new **Color filter** row, first in F10 and under Graphics, Effects & world in the launcher, takes it off, and Off is the default. Set it to On for the game's own look; the change shows at once, with no shader work. It is experimental and works on game build 1.0.2.1; Console parity keeps the tint.

**F10 menu.** Closing the menu with Esc and holding the key no longer opens the game's pause menu: a key or button held as the menu closes stays away from the game until you let it go. F7 no longer changes the camera when the launcher fixes it, for example under Console parity; it says so, as Enter does. When the launcher's Input sets the button prompts, the Button prompts row says so instead of offering a choice that does nothing. On a controller, B now cancels a key rebind, which used to wait for a keyboard key. Several status lines were wrong and now say what runs: Reflex while DLSS frame generation needs it, XeSS frame generation before the next start, sharpening with XeSS, and Ray Reconstruction with another upscaler. A rebind now says the key icons change at the next start. With the menu open, the DualSense touchpad no longer moves the game's cursor.

**Controller and keyboard.** Moving the mouse during a lockpick or hotwire no longer stops the controller's stick. Alt+Enter no longer presses what Enter is bound to. An Xbox controller no longer gets the PlayStation trigger notch and rumble when a DualSense is also connected, and two DualSense controllers both work. If bindings.ini can't be saved, F8 and [ ] leave the setting as it was and say why in the log.

**Picture.** Ray Reconstruction with DLAA could show the scene through walls on cards that share render target memory. It now falls back to plain DLSS there and says so in the F10 menu. Its buffers are let go when you switch to FSR or XeSS. The shadow tiles' entity boxes no longer read nothing in part of the screen. Copies of memory the game takes back for the card are now always let go, and two rarer faults in video memory bookkeeping and the ray-tracing compaction queue are fixed.

**Game.** The texture cache now keeps 20 GB of its drive free. A save slot that lost a file could not be saved again; the broken slot is now set aside (kept as a `.broken` folder) and the game saves anew. When the game restarts itself, the new copy waits for the old one to end before it loads mods.

**Launcher.** Stop, and closing the launcher while the game runs, now close the game the way Alt+F4 does, so it ends on its own and writes what it needs; it is only ended by force if it hasn't closed after 30 seconds, or at a second Stop. Prepare Shaders now uses the same shader settings as Play under Console parity or with Fast shader math off, so those shaders aren't translated again at the first start. Typing in the sensitivity box works again. Analog triggers shows On, the game's default. HDR Off no longer shows as changed. The Input row can no longer be reset to blank, which disabled Play. A second launcher brings the first one to the front instead of opening. launcher.log is trimmed past 8 MB, broken downloads are cleaned up, and the cache clean-up stops when you press Play. A settings save from the launcher no longer overwrites a change made in F10 at the same moment. If launcher-config.json can't be read, a copy is kept before it is replaced.

Nothing here changes the shaders, so Prepare Shaders isn't needed. To update, extract the new zip over your Beer folder.

## 0.11.1

Three fixes for things reported on 0.11.0.

The game showed enlarged ("zoomed in") at 2560×1440. The likely cause is a memory saver that draws the interface at 1080p on graphics cards with less than about 10 GB of video memory: it was on by default and is off again. If you set your resolution to 3840×2160 to get around it, you can go back to your own.

The launcher said 14 of 232 shader files were missing on a complete install, and its Restore button failed with "HTTP 404". Nothing was missing: those 14 are old replacements Beer no longer ships, and the launcher now leaves them out of its count. If shader files really are missing, it asks you to extract the shader-replace folder from beer-win64.zip again, because Beer's download page isn't public. For the same reason, turning on the trainer without its files no longer tries a download: it tells you to extract beer-trainer.zip.

After the F10 menu was closed, the controller, keyboard and mouse could stop working until you switched away from the game and back (Alt+Tab). Windows also reports a controller's buttons and triggers as keyboard keys, and one of those can stay "held" with the controller at rest. The menu waited for every key to be let go before giving the game its input back, so it waited for good. Beer no longer reads those controller keys as keyboard keys, and after a second the game gets its input back whatever is still reported held. The same stuck key is the likely reason a mission that uses the triggers and sticks took only the keyboard, not the controller, until it ended.

Nothing else changed. The shaders are not translated again, so Prepare Shaders isn't needed; the first start just takes a little longer once. To update, extract the new zip over your Beer folder.

## 0.11.0

Beer is now simply Beer, and it is shared directly rather than from a public page. The launcher no longer checks for updates: to update, extract the new zip over the old folder. The Credits page, the community buttons and the links to the project page are gone; the license texts are still in the `licenses` folder (More, Help, **Licenses**).

The main change is speed. The engine work of this release (command list recording, submission, the recording threads, pipelines made ahead by where you are, ray-tracing structures, texture streaming and audio) is on by default, in the set it was measured with. The game's FPS cap is now 60 instead of 30 when it is left on Auto; pick 30 under **Graphics → Frame-rate cap** to keep the old cap. Everything else you chose stays as it was: DLSS, frame generation, resolution and the game's own weather.

In our testing on an RTX 4070 SUPER at 2560×1440 with DLSS Quality and frame generation, the game ran at about 38 frames a second on average with the 60 cap, with 1% lows about 31, where 0.10.0 holds 30. That is one PC and a short drive through the city, so tell us how it runs on yours. With frame generation on a 60 Hz screen the game itself still runs at 30, because two shown pictures fill each pair of refreshes; a 120 Hz or faster screen is needed to see more.

**After updating, the first start is slow once.** The shader translator changed, so press **Prepare Shaders** first, then **Play**, and wait at the menu until the progress panel (top left) is done.

### Fixed

The grainy, flickering shade beside cars and trucks in daylight is gone. The indirect light now keeps a short history wherever the last frame lines up, and averages the few pixels that have none with their neighbours. It is on by default: **Steady shadows near vehicles** (Graphics, Image quality) turns it off.

Returning the frame-rate cap to Default in `F10` now gives Beer's 60, not the game's 30.

Against the crash reported after about half an hour of play, a descriptor table is now built whole when the list from the frame before is short. Ray-tracing builds are bounded by the range the game gave them, a readback's upload is taken as one snapshot, and the card's copies are ordered after the writes they read. Kept textures are dropped while the card is over its memory target, so long sessions no longer creep up in video memory.

Picture fixes: a blue outline on water edges with DLSS, a blurred interface at 1440p, and the shadow cascades replacement on RTX 50 cards with drivers 616 to 620, which is now left out there. Sound fixes: crackling on 8-core/16-thread CPUs under load, the reverb's echo carried into the next block, and the audio decoder's input kept in place while it is read. Varied weather starts on the game builds whose tick hook it could not find before, and mesh pipelines made in play are kept warm.

### Graphics cards and processors

The launcher recommends settings by video memory for 6, 8, 12 and 16 GB cards on a new install, and shows them under **Recommended** on an existing one. Cards under 10 GB keep frame generation at 2× and no spare DLSS feature, and use smaller memory blocks. 12 and 16 GB NVIDIA cards share the render target pool when it would take too much of their budget. Intel processors no longer stop on every AMD-only instruction the game uses: the wait instructions and `insertq` are patched where they first run.

### New, off by default

DLSS 5 neural rendering, with its resolution in the same modes as DLSS (Native / DLAA down to Ultra Performance) and a one-click download of its model. Reflex 2 Frame Warp, with its runtime download. An HDR tone mapper. **Frame pacing** (Cap, Smooth or Off) and a **Shown FPS cap**, which is Auto by default (just under your screen's refresh). **Console parity**, to compare against the console. Keys that follow the game's controller layout, and a **Vehicle Horn** row. **Record frame times and memory** under On-screen info. A Linux launcher that runs Beer through Proton or Wine. Mouse analog triggers for the safe drills are on by default and can be turned off under Controls or in `F10`.

The shader cache now cleans out old shader sets and old drivers' pipelines once a day.

## 0.10.0

Fixes for what players reported on 0.9.0, a new launcher layout, and three optional extras. No default of the measured setup changes: the same DLSS mode and preset, frame generation, the game's 30 cap and fast shader math.

**After updating, the first start is slow once.** This release changes the shader translator, so the shaders are translated again and the graphics driver builds its pipelines again. Press **Prepare Shaders** first (about 10 to 15 minutes), then **Play**, and wait at the menu until the progress panel (top left) is done (about 10 to 15 minutes more on an install that has been played). Later starts are quick.

### Fixed

- Dark blocks and missing light over the lower part of the screen when the game renders above about 2560×1440: native 4K, and the wide sizes at native resolution up to 5120×2160. The game lights the screen in one large batch of GPU work, and only its first part ran at those sizes.
- Square black blocks and grainy columns in indoor shadows with ray-traced local shadows.
- Series X with **Ultrawide** on stopped at the start when the launcher's Resolution was one of the game's own sizes (for example 2560×1440 on a 3440×1440 monitor). The back buffers are now sized for the picture the game really makes.
- Against the crash with no message (`0xC0000409`) reported when leaving an interior: the threads that translate draw lists and build pipelines have a larger stack, and a failure in one pipeline no longer takes the game down. The two camera hooks that could end the game silently now name themselves in `crashes.log` first.
- Blinking or wrongly textured smoke and particles.
- A possible GPU hang in compute effects whose lanes leave a loop at different times.
- Blocks in screen-space reflections, striped reflections with the Ultra global illumination preset, and bright fringes on water at night.
- Clouds and other thick 3D textures laid out wrongly; fringes where two HDR textures shared memory; fog tiles that took the place of visible ones.
- Textures that flashed while streaming: the last complete version stays on screen when an update fails or memory is short.
- A draw with unreadable indirect arguments is left out instead of stopping the GPU.
- Against the black screen after **Alt+Enter** reported on some PCs: Windows' own full-screen switch is now kept off in every path, and a switch is logged.
- The game ends cleanly when its window is closed or lost (Alt+F4, End task, `F10` Exit).
- Changing **Reflection Quality** in `F10` applies at the next start instead of resetting the renderer live, which could crash.
- A startup crash when Windows denies NVIDIA's model cache folder: Streamline is skipped and DLSS stays on.
- No start without a usable graphics card: Beer stops with a message before the game runs.
- Saves: commits are written through to the disk, an unreadable old save is never deleted by the migration, and damaged or oversized save reads are refused.
- Game archives: reads are checked and retried, and a bad size can no longer ask for memory past the file.
- `settings.ini`: an `F10` save keeps what the launcher wrote meanwhile, and is written safely.
- Audio: decode order, overlapping buffers, invalid samples in the reverb, and a fallback when the spatial audio endpoint cannot be set up.
- Memory: upload blocks of an abandoned recording are freed; ray-tracing compaction buffers are only made for full builds.
- The pipeline list files survive a torn or damaged line (after a crash or a full disk).

### New

- **Weather** (Game): *Game's own* (the default, as the game ships), *Fix only* (the earlier Dynamic Weather Fix) or *Varied*, with **Weather variety** from Low to Extreme. A config that had the weather fix on keeps it as *Fix only*.
- **Trainer menu** (Game): an optional in-game menu, off by default. It ships in the `trainer` folder and is loaded only while the toggle is on. Its menu key is `U`.
- **Native keyboard & mouse (TrueKeys)** (Controls): optional. The launcher downloads the mod, checks its SHA-256, installs it into the game folder and removes it again when turned off; its settings file is kept.
- **Ultimate Edition** is on by default. A 0.9.0 config is switched on once; turn it off on **Game** if you do not own it, and it stays off.
- **FPS counter** (Graphics, On-screen info): choose the corner; the default is now top left, with the shader progress panel below it.
- **Ultrawide sizes in Resolution**: 2560×1080, 3440×1440, 3840×1600 and 5120×2160 (21:9), 3840×1080 and 5120×1440 (32:9). Picking one runs the game at that size without the **Ultrawide** switch, which still uses your monitor's own size. The dropdown shows each size's shape.
- **Open folder** for the saves, on Home and on Game.
- **Prepare Shaders** names the shaders it leaves out, by reason.

### Keyboard, mouse and controller

- **Key style** (Controls, and `F10` → Controls): **Smart** is the keyboard as before, laid out for the game's Classic controller scheme. **Simple** is new: every key presses one pad button, everywhere, so it works with any controller scheme in the game's settings. Its starting keys are Enter or Space for A, Backspace for B, `X` and `Y`, Q and E for the bumpers, the mouse buttons (or Z and C) for the triggers, F or Shift and H or the middle mouse button for the stick clicks, Esc and Tab for Menu and View, the arrow keys for the D-pad, WASD to move and the mouse (or IJKL) to look. Each style keeps its own keys, and Smart stays the default.
- **Confirm in menus** (Controls, Menus & D-Pad; Smart style): a key added there only confirms while a game menu or the map is open. Add Space and it confirms in menus and still only jumps in the world.
- A controller opens the `F10` menu with **View + Menu** held together.
- Mouse: a quick click on the map is kept when Windows delivers the button-up late, a click or drag cut off by `F10` or by leaving the window no longer sticks, and the camera keeps following the mouse through slow frames.

### Launcher

- A new layout in plain words: **Home**, **Graphics**, **Controls**, **Game**, **Fix & update** (PC Setup and Downloads on one page) and **More** (launcher options, advanced engine tuning, the game log, credits). Every setting is on one line, with a dot and a reset on the ones you changed.
- **Search** above the sidebar (`Ctrl+K`) finds any setting by its name or a common word for it, and jumps to it.
- Updates install as one step and are put back if anything fails. From this version on they include the `trainer` folder.
- Updated from 0.9.0 inside the launcher? Its updater leaves the `trainer` folder out. Turning **Trainer menu** on then downloads the two files from this release, checked against its SHA-256 list and against the hashes built into the launcher.
- Controls edit the same `bindings.ini` the game reads, and write it safely.
- Save import writes fresh files, and **Pick folder** finds the saves inside the folder you choose.
- Clearer messages: a missing import is named, a GPU hang is told apart from a driver reset, and the CPU is checked for AVX2 before the first start.

## 0.9.0

The first release of Beer.

### Launcher

- A new launcher in black and pastel red: a wide, responsive layout from the smallest window to 4K, with every setting on one line (pill groups that do not fit become dropdowns), in all 12 languages.
- **Home** lists every step before the first start, each with its own button: download the runtimes, choose the game folder, locate the texture tables, apply the NVIDIA shader heap, choose your input (keyboard and mouse, Xbox or PlayStation controller, or automatic), and import saves. **Play** turns on when the required steps are done.
- **Downloads**: one button fetches the runtimes this PC and its settings use (the rest are marked *Not needed*), each from its official source, checks its SHA-256 and puts it where Beer loads it.
- **Saves**: export every save to one `.zip`, and import such a backup; the current saves are kept as a backup first.
- **NVIDIA shader heap**: one button (one administrator prompt) raises the driver's shader memory for `beer.exe`, against *device removed* resets.
- **Recommended**: one button reads the graphics card, video memory, CPU threads, memory and monitor, and sets the console profile, resolution, DLSS mode, Ray Reconstruction, world detail, texture detail and shader build threads to match.
- **Desktop shortcut**: on PC Setup, with the Beer icon or an `.ico` of your choice.
- **Controls**: a key bound to two actions read at the same time is marked; one-key actions no longer offer a second key.
- **Save logs** (sidebar): asks where to save, then writes the latest logs, a summary of the PC and the game's settings as one `.zip` to attach to a problem report, with the Windows user name and PC name left out.
- The window opens at about 60% of the screen's width, centred, instead of 1040×700.
- Each release has the source of that build as `beer-<version>-source.zip`.

### Game

- The texture tables are read from your own `texpack.bin`: the launcher checks it and keeps it beside `beer.exe`, and `beer.exe` asks for it when it is missing. It is not part of the source or the release.
- New installs start from the measured setup: DLSS Quality (preset M) with Ray Reconstruction, DLSS frame generation 2×, Reflex, sharpening 0.4, draw distance, crowds and traffic at 125%, depth of field off, the game's 30 cap, the Series X profile at 2560×1440 and high shader build threads.
- Fast shader math is on by default (a Settings, Advanced switch turns it off).
- A restyled in-game settings menu (`F10`) and performance overlay (`F9`, now top right); the shader building progress shows top left.
- **Exit game** at the top of every `F10` page: A / Enter twice closes the game the way Alt+F4 does.
- A beer mug icon for the launcher, `beer.exe` and the game window.
- Mouse and keyboard: a line in `bindings.ini` that cannot be read is skipped and named in the log, instead of turning mouse and keyboard off; a one-key action given several keys uses the first; an `F10` rebind keeps an action's other keys; the stick sensitivity a file leaves out matches the default file.
