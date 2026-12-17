BEER - SETUP GUIDE
==================

Beer: a fast compatibility layer that runs a console title natively on
Windows (NVIDIA RTX).

Read this once, top to bottom. Setting up takes about ten minutes, plus the
downloads.


WHAT IS IN THIS ZIP
-------------------

  beer-launcher.exe        The launcher. Always start Beer with this file.
  beer.exe                 The program the launcher starts. Keep this exact
                           name: the NVIDIA fix in step 4 is tied to it.
  shader-replace\          Tuned shaders. Keep this folder beside beer.exe.
  licenses\                License texts of included third-party code.
  LICENSE                  Beer's license (GNU GPL, version 3 or later).
  CHANGELOG.md             What changed in each version.
  README.txt               This guide.


WHAT YOU SUPPLY (NOT INCLUDED)
------------------------------

  * Your own copy of the game: the folder that contains
    game_scarlett_master.exe
  * texpack.bin: the texture tables file (77,982 bytes). Beer cannot read
    the game's textures without it, and it is not part of Beer.


WHAT YOUR PC NEEDS
------------------

  * An NVIDIA GeForce RTX card (20 series or newer) with a current driver.
    AMD and Intel graphics cards are not supported.
  * Windows 10 or 11, 64-bit.
  * A CPU with AVX2 (Intel 4th generation or newer, any AMD Ryzen).
  * About 15 GB free on the drive for shader and texture caches.
  * Microsoft Edge WebView2 (already part of Windows 11 and current
    Windows 10; the launcher needs it to open).


SETUP, STEP BY STEP
-------------------

1. Make a folder for Beer, for example:

       D:\Beer

   Do not use the game folder, Program Files, or a OneDrive folder.
   Beer writes files beside itself, so the folder must be writable.

2. Extract the whole zip into that folder (right-click beer-win64.zip,
   Extract All). Keep every file together. You should now have:

       D:\Beer\beer-launcher.exe
       D:\Beer\beer.exe
       D:\Beer\shader-replace\...

   (If Windows extracted into D:\Beer\beer-win64\, that is fine: just keep
   using that folder.)

3. Double-click beer-launcher.exe.
   If Windows shows "Windows protected your PC", click "More info", then
   "Run anyway". Beer is not code-signed.

4. On the Home page, the "Before you play" card lists the steps. Do them
   in order; each has its own button.

   Step 1  Downloads  ->  press "Download"
           Downloads only what your graphics card and settings use, from
           the official sources, checks each file's SHA-256, and puts it
           beside beer.exe:

               D3D12\          Direct3D 12 Agility runtime (always)
               SDL3.dll        Controller support (always)
               dlss\           NVIDIA DLSS and Ray Reconstruction
               streamline\     NVIDIA Streamline (frame generation, Reflex)
               dlss-int8\      DLSS INT8 accelerator (RTX 20/30 only)
               mfg\            Frame generation unlock (RTX 20/30, or
                               3x/4x on RTX 40)
               fsr\            AMD FidelityFX (only if you choose FSR)
               xess\           Intel XeSS (only if you choose XeSS)

           The Downloads page marks the others "Not needed"; install one
           there if you switch to it.

           When it is done the step shows a tick, and "Details" opens the
           Downloads page with each package.

   Step 2  Game folder  ->  press "Choose Folder"
           Pick the folder that contains game_scarlett_master.exe.
           The launcher checks it.

   Step 3  Texture tables  ->  press "Browse"
           Pick your texpack.bin. Any file name works: the launcher checks
           the size and checksum and refuses a wrong file. It saves a copy
           as:

               D:\Beer\texpack.bin

           (If you ever start beer.exe without it, beer.exe asks for the
           file itself.)

           No file? Get it where you got Beer.

   Step 4  NVIDIA shader heap  ->  press "Apply", then "Yes"
           Windows asks once for administrator rights. This adds beer.exe
           to an NVIDIA driver profile that gives the driver more shader
           memory. Without it the game can be reset by the driver with
           "device removed" errors (0x887A0005), mostly on 8 GB cards.
           The profile matches the file name beer.exe: do not rename it.

           Without the launcher: open PowerShell as administrator in the
           Beer folder and run   .\beer.exe nvprofile

   Step 5  Input  ->  pick from the list
           Choose how you play: "Keyboard & mouse", "Xbox controller",
           "PlayStation controller" or "Automatic". It sets the button
           prompts in the game; the controller choices also hide the
           mouse pointer. Play stays off until you choose. Change it later
           on Controls (How you play).

   Step 6  Saves (optional)  ->  "Import"
           Restores a backup .zip made with "Export". See SAVES below.

5. Press Play (bottom right).

   THE FIRST START IS SLOW, ONCE. Beer translates the game's shaders, and
   then builds the pipelines the game draws with from them. Both are
   saved: the next starts are quick.

     a. Before the first start, press "Prepare Shaders" (next to Play). It
        translates every shader: about 10 to 15 minutes on an 8-core CPU.
     b. Press Play and wait at the game's menu until the progress panel
        (top left) is done: a few minutes on a new install, with the CPU
        busy. If you play before it finishes, the game freezes for a
        moment each time something new appears.

   In the first hours the game still meets effects for the first time;
   each one is built once and kept, so short hitches fade out as you play.

   An update that changes the shader translator repeats both steps once,
   and the wait at the menu is then longer (10 to 15 minutes), because
   everything you have met so far is built again. 0.10.0 and 0.11.0
   are such updates. Keep Beer and the game on an SSD: on a hard disk both steps,
   and loading, are much slower.

6. Optional: the "Fix & update" page (left sidebar) checks the usual causes of
   crashes and low frame rates (pagefile, driver, overlays, texture tables,
   shader heap) and offers a fix for each.

7. Optional: on More (Launcher), "Desktop shortcut" puts "Beer" on your
   desktop with the Beer icon. "Custom icon..." uses an .ico file
   of your choice instead.


YOUR BEER FOLDER WHEN SET UP
----------------------------

    D:\Beer\
        beer-launcher.exe
        beer.exe
        texpack.bin          (step 3)
        SDL3.dll             (step 1)
        D3D12\  dlss\  dlss-int8\  streamline\  mfg\  fsr\  xess\   (step 1)
        shader-replace\
        trainer\             (the optional trainer menu)
        scripts\  licenses\
        LICENSE  CHANGELOG.md  README.txt


WHERE BEER KEEPS YOUR SETTINGS AND SAVES
----------------------------------------

Paste this into the Explorer address bar to open the folder:

    %APPDATA%\app.beer.launcher

Inside it:

    launcher-config.json       The launcher's settings.
    data\7952987A\settings.ini Graphics settings (also changed in game, F10).
    data\7952987A\saves\       Your saves.
    cache\                     Shader and texture caches. Can grow past
                               10 GB. Safe to delete; it is rebuilt (the next
                               start is slow again).
    logs\                      A log of each run.

Keys and mouse settings are in bindings.ini in the game folder (or in
data\ if the game folder cannot be written). Edit them on Controls, or
in game with F10.

To open the saves folder from the launcher: Home (Saves) or Game (Saves),
"Open folder".

Portable mode: to keep all of this inside the Beer folder instead, create
an empty file named

    beer-portable.txt

next to beer-launcher.exe BEFORE the first start.


DEFAULT SETUP
-------------

A new install starts with this setup, the one Beer is measured with (an
RTX 4070 SUPER at 1440p). Change anything on Graphics, Controls and Game,
or in game with F10. The search box above the sidebar (Ctrl+K) finds any
setting by name.

    Console profile        Series X
    Output resolution      2560x1440, borderless
    Upscaler               DLSS Quality, preset M
    Ray Reconstruction     On
    Frame generation       DLSS, 2x
    NVIDIA Reflex          On
    Frame-rate cap         60
    Draw distance, crowds,
    traffic                125%
    Sharpening             0.4
    Fast shader math       On (More, Advanced)
    Shader build threads   High (three quarters of your CPU threads)
    Input                  Chosen at the first start (step 5)
    Weather                The game's own
    Ultimate Edition       On (turn it off on Game if you do not own it)
    FPS counter (F9)       Top left

A DIFFERENT PC? Press "Recommended" (on Home, above Quick settings). It
reads your graphics card, video memory, CPU threads, memory and monitor,
and sets the console profile, resolution, DLSS mode, Ray Reconstruction,
draw distance, crowds, traffic, texture detail and shader build threads to
match.

Fast shader math lets the shader translator use faster float math. If you
see black or sparkling pixels, turn it off; shaders are translated again
on the next start.



OPTIONAL EXTRAS
---------------

All of these are off unless you turn them on.

  * Weather (Game page)
      "Game's own" follows the story chapters, as the game ships. "Fix
      only" turns on the fixes for weather progression and the seasonal
      schedule (the earlier "Dynamic Weather Fix"). "Varied" brings
      changing weather with fair and rough spells; "Weather variety" sets
      how much it changes. Story missions keep their own weather.
  * Trainer menu (Game page)
      An in-game menu of extras, shipped in the trainer\ folder and loaded
      only while the toggle is on. Open it in the game with its menu key
      (U by default). Its license is in the licenses\ folder.
  * Native keyboard & mouse (TrueKeys) (Controls page)
      Downloads the TrueKeys mod, checks it and installs it into the game
      folder; turning it off removes it again. Controllers are ignored
      while it is on.
  * FPS counter (Graphics page, On-screen info)
      The corner the F9 counter is drawn in.


SAVES: EXPORT AND IMPORT
------------------------

On Home (Saves step) and on the Game page (Saves):

  * Open folder  opens the saves folder in Explorer.

  * Export  writes every save into one .zip file wherever you choose, for
            example beer-saves-2026-12-14.zip. Keep it as a backup, or take
            it to another PC.
  * Import  restores such a .zip (or a zip of a saves folder). Your current
            saves are backed up first, never deleted.

Close the game before you export or import.
Coming from another install? The Game page (Saves) finds the saves of other
installs on this PC, or press "Pick folder" to choose one.


IN-GAME KEYS
------------

    F10          Settings menu, including live key bindings. Its top
                 row, Exit game, closes the game (A / Enter twice).
                 On a controller: View + Menu together.
    F9           Performance overlay (frame rate, frame time, video memory)
    F7           First-person view
    F8           Vehicle camera auto-center: auto, off, on
    F6           Lock or free the mouse cursor
    F5           Switch between keyboard driving and on-foot controls
    [  and  ]    Aim sensitivity
    Alt+Enter    Borderless or windowed

"Key style" (Controls page, or F10) picks how the keyboard works:

  * Smart (the default): keys know where you are, so W and S are gas and
    brake in a car, Space is the handbrake, Q and E turn an aircraft. They
    are laid out for the game's "Classic" controller scheme: choose
    Classic in the game's settings.
  * Simple: every key presses one pad button, everywhere, so any
    controller scheme in the game's settings works. Starting keys:
        Enter or Space      A
        Backspace           B
        X / Y               X / Y
        Q / E               left / right bumper
        right / left mouse button, or Z / C     left / right trigger
        F or Shift          left stick click
        H or middle mouse button                right stick click
        Esc / Tab           Menu / View
        arrow keys          D-pad
        WASD                move
        mouse or IJKL       look
    Each style keeps its own keys.

  * "Confirm in menus" (Smart style, Menus & D-Pad): a key added there
    only confirms while a game menu or the map is open. Add Space and it
    confirms in menus and still only jumps in the world. It needs "Menu &
    Map Mouse Cursor" on.
  * The Controls page marks a key bound to two actions that are read at
    the same time (one press would do both).
  * A rebind in F10 replaces the first key of an action and keeps the
    others. Delete clears the action.
  * A line in bindings.ini that Beer cannot read is skipped and named in
    the log; every other key still works.


TROUBLESHOOTING
---------------

  * The game closes with "device removed" or 0x887A0005
      Do step 4 (NVIDIA shader heap). Keep the name beer.exe. Update the
      NVIDIA driver.
  * "Texture tables missing" or the file is refused
      Step 3: press Browse and pick the right texpack.bin (77,982 bytes).
  * Black or sparkling pixels
      Turn off Fast shader math (More, Advanced) and start again.
  * Low or uneven frame rate, or freezes of a few seconds
      The first start builds shaders and pipelines: wait at the menu until
      the progress panel is done (see step 5). Close overlays and
      recorders, make sure the GPU is not power or temperature limited,
      and look at the Fix & update page.
  * The launcher does not open
      Install Microsoft Edge WebView2 Runtime from Microsoft.
  * The mouse pointer stays visible with a controller
      Choose "Xbox controller" or "PlayStation controller" under Input
      (Home, step 5, or Controls).
  * The game looks too big or too small for your screen
      Press "Recommended", or set Resolution on Home (Quick settings).
  * Ultrawide monitor
      Pick your size under Resolution (for example 3440x1440, 21:9), or
      turn on Ultrawide (Graphics, Display) to use the monitor's own size.
  * Anything else
      More, Game log shows the current run's log; older logs are in
      %APPDATA%\app.beer.launcher\logs.

To report a problem, press "Save logs" on More (Launcher, Help) and
choose where to save. It writes one .zip with the latest logs, your
graphics card, driver, Windows version and game settings; your Windows
user name and PC name are left out. Send that file with your report to
whoever shared Beer with you.


UPDATING
--------

Extract the new zip over the old Beer folder: your settings, saves and
caches are kept. The launcher does not check for updates itself.


UNINSTALLING
------------

1. Export your saves first (see SAVES).
2. Delete the Beer folder (for example D:\Beer).
3. To remove settings, saves and caches too, delete
   %APPDATA%\app.beer.launcher


LICENSE
-------

Beer is free software under the GNU General Public License, version 3 or
later (see LICENSE), without any warranty. It is a modified version of
earlier work under the same license, changed in December 2026. The source
code of this exact build is beer-<version>-source.zip, shared beside the
program zip. Third-party components keep their own licenses; their texts
are in the licenses\ folder.
