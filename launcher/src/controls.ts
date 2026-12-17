import type { Definition, LaunchOptions, MoreTab, Paths, Tab } from './types'

export interface PathFieldMeta {
  key: keyof Paths
  label: string
  shortLabel: string
  optional?: boolean
  advanced?: boolean
  ext?: string
  help: string
}

export const pathFields: PathFieldMeta[] = [
  {
    key: 'gameDir',
    label: 'Game Folder',
    shortLabel: 'Game',
    help: 'Folder containing game_scarlett_master.exe',
  },
  {
    key: 'beerExe',
    label: 'Beer Core (beer.exe)',
    shortLabel: 'beer.exe',
    ext: 'exe',
    help: 'Path to beer.exe',
  },
  {
    key: 'dataDir',
    label: 'Data Directory',
    shortLabel: 'Data',
    help: 'Saves and settings.ini',
  },
  {
    key: 'cacheDir',
    label: 'Shader Cache Directory',
    shortLabel: 'Cache',
    help: 'Compiled shaders and pipeline cache',
  },
  {
    key: 'bindings',
    label: 'Mouse & Keyboard Bindings',
    shortLabel: 'Bindings',
    optional: true,
    ext: 'ini',
    help: 'Optional custom bindings.ini file',
  },
  {
    key: 'shaderReplace',
    label: 'Shader Replacements Folder',
    shortLabel: 'Shaders',
    optional: true,
    advanced: true,
    help: 'Leave blank to use bundled shader-replace/',
  },
]

export type LaunchControlType = 'segmented' | 'select' | 'toggle' | 'integer' | 'decimal' | 'dll'

export interface LaunchFieldMeta {
  key: keyof LaunchOptions
  label: string
  description: string
  /** Longer help behind the row's "?". */
  help?: string
  control: LaunchControlType
  choices?: [string, string][]
  placeholder?: string
  unit?: string
  min?: number
  max?: number
}

const pairChoices = (...values: string[]): [string, string][] => values.map(v => [v, v])

/** The input choices on Home and in Settings → Game & Paths. */
export const inputChoices: [string, string][] = [
  ['auto', 'Automatic'],
  ['keyboard', 'Keyboard & mouse'],
  ['xbox', 'Xbox controller'],
  ['playstation', 'PlayStation controller'],
]

export const launchFields: LaunchFieldMeta[] = [
  {
    key: 'input',
    label: 'Input',
    description: 'Sets the button prompts in the game. Controller choices also hide the mouse pointer.',
    control: 'select',
    choices: inputChoices,
  },
  {
    key: 'trueKeys',
    label: 'Native keyboard & mouse (TrueKeys)',
    description: 'Controllers are ignored while it is on.',
    control: 'toggle',
  },
  {
    key: 'trainer',
    label: 'Trainer menu',
    description: 'Optional in-game menu. Open it with the menu key.',
    help: 'An optional menu of extras inside the game, made by other modders and shipped with Beer. It is off by default; turning it on copies its files into the data folder, and Play loads it. Some antivirus tools flag game mods like it.',
    control: 'toggle',
  },
  {
    key: 'preloadThreads',
    label: 'Shader build threads',
    description: 'CPU threads that build shaders while loading. High builds them faster.',
    control: 'select',
    choices: [
      ['auto', 'Auto'],
      ['medium', 'Medium'],
      ['high', 'High'],
      ['max', 'Max'],
    ],
  },
  {
    key: 'console',
    label: 'Console Profile',
    description: 'Series S uses less video memory. Series X shows more detail.',
    control: 'segmented',
    choices: [
      ['series-s', 'Series S'],
      ['series-x', 'Series X'],
    ],
  },
  {
    key: 'useMfgUnlocker',
    label: 'Frame generation unlocker',
    description: 'Enables DLSS frame generation on RTX 20, 30 and 40 series cards.',
    control: 'toggle',
  },
  {
    key: 'perfOverlay',
    label: 'Performance Overlay',
    description: 'Press F9 to show FPS, frame time and video memory use.',
    control: 'toggle',
  },
  {
    key: 'perfCorner',
    label: 'FPS counter',
    description: 'The screen corner the counter is drawn in.',
    control: 'segmented',
    choices: [
      ['top-left', 'Top left'],
      ['top-right', 'Top right'],
      ['bottom-left', 'Bottom left'],
      ['bottom-right', 'Bottom right'],
    ],
  },
  {
    key: 'hidePipelineBanner',
    label: 'Hide compilation progress',
    description: 'Hides the progress bar. Compilation continues in the background.',
    control: 'toggle',
  },
  {
    key: 'recordMetrics',
    label: 'Record frame times and memory',
    description: 'Writes a file per run to the logs folder, to compare runs or send with a report.',
    control: 'toggle',
  },
  {
    key: 'dsTriggers',
    label: 'DualSense Adaptive Triggers',
    description: 'Feel resistance in the L2 and R2 triggers.',
    control: 'toggle',
  },
  {
    key: 'dsTriggerStrength',
    label: 'Trigger Strength',
    description: 'Adjusts trigger resistance.',
    control: 'select',
    choices: [
      ['strong', 'Strong (PS5)'],
      ['medium', 'Medium'],
      ['weak', 'Weak'],
      ['off', 'Off'],
    ],
  },
  {
    key: 'dsLightbar',
    label: 'Light Bar',
    description: 'Dynamic changes color with the game.',
    control: 'select',
    choices: [
      ['dynamic', 'Dynamic (game)'],
      ['off', 'Off'],
      ['blue', 'Blue'],
      ['red', 'Red'],
      ['amber', 'Amber'],
      ['magenta', 'Magenta'],
      ['white', 'White'],
    ],
  },
  {
    key: 'dsHaptics',
    label: 'DualSense Haptics (USB)',
    description: 'Connect by USB for detailed vibration effects.',
    control: 'toggle',
  },
  {
    key: 'ultrawide',
    label: 'Ultrawide',
    description: 'Fits the game and menus to a wide screen.',
    help: 'Uses the size of your monitor. To choose the size yourself, pick a 21:9 or 32:9 size under Resolution instead: the game then runs at that size without this switch.',
    control: 'toggle',
  },
  {
    key: 'allowTearing',
    label: 'Allow tearing',
    description: 'Reduces input delay. Turn off if you see horizontal lines.',
    control: 'toggle',
  },
  {
    key: 'vsync',
    label: 'VSync',
    description: 'Prevents screen tearing but can add input delay.',
    control: 'toggle',
  },
  {
    key: 'framePacing',
    label: 'Frame pacing',
    description: 'Cap keeps the FPS cap. Off and Smooth remove it.',
    control: 'segmented',
    choices: [
      ['cap', 'Cap'],
      ['smooth', 'Smooth'],
      ['off', 'Off'],
    ],
  },
  {
    key: 'frameCapShown',
    label: 'Shown FPS cap',
    description: 'Caps pictures shown per second, generated frames included.',
    control: 'select',
    choices: [
      ['off', 'Off'],
      // `beer_gpu::framepace`: just under the refresh (59 at 60 Hz, 138 at 144 Hz).
      ['auto', 'Auto (just under the screen\'s refresh rate)'],
      ['30', '30'],
      ['40', '40'],
      ['45', '45'],
      ['60', '60'],
      ['90', '90'],
      ['120', '120'],
      ['144', '144'],
      ['165', '165'],
      ['240', '240'],
    ],
  },
  {
    key: 'gameLanguage',
    label: 'Game Language',
    description: 'Changes game text and subtitles.',
    control: 'select',
    choices: [
      ['auto', 'System Default'],
      ['en-US', 'English'],
      ['fr-FR', 'Français'],
      ['de-DE', 'Deutsch'],
      ['it-IT', 'Italiano'],
      ['es-ES', 'Español (España)'],
      ['es-MX', 'Español (Latinoamérica)'],
      ['pt-BR', 'Português (Brasil)'],
      ['pt-PT', 'Português (Portugal)'],
      ['ru-RU', 'Русский'],
      ['pl-PL', 'Polski'],
      ['ko-KR', '한국어'],
      ['zh-CN', '简体中文'],
      ['zh-TW', '繁體中文'],
    ],
  },
  {
    key: 'autoMinimize',
    label: 'Minimize Launcher While Playing',
    description: 'Restores the launcher when you quit the game.',
    control: 'toggle',
  },
  {
    key: 'cleanCache',
    label: 'Clean old shaders',
    description: 'Once a day, removes the shaders and pipelines of earlier versions and drivers left unused for 14 days. Never the ones in use.',
    control: 'toggle',
  },
  {
    key: 'skipIntro',
    label: 'Skip Intro Movies',
    description: 'Skips the startup logos.',
    control: 'toggle',
  },
  {
    key: 'weather',
    label: 'Weather',
    description: "Game's own follows the story chapters.",
    control: 'segmented',
    choices: [
      ['game', "Game's own"],
      ['fix', 'Fix only'],
      ['varied', 'Varied'],
    ],
  },
  {
    key: 'weatherVariance',
    label: 'Weather variety',
    description: 'How much Varied weather changes.',
    control: 'segmented',
    choices: [
      ['low', 'Low'],
      ['medium', 'Medium'],
      ['high', 'High'],
      ['extreme', 'Extreme'],
    ],
  },
  {
    key: 'asyncCompute',
    label: 'Async Compute Queue',
    description: 'Can improve smoothness. Turn off if your graphics driver crashes.',
    control: 'toggle',
  },
  {
    key: 'lazyPipelines',
    label: 'Lazy Pipeline Compilation',
    description: 'Loads faster but new areas may stutter the first time.',
    control: 'toggle',
  },
  {
    key: 'subrenderWorkers',
    label: 'Rendering threads',
    description: 'CPU threads used for rendering. Choose 5 to 8.',
    control: 'select',
    choices: pairChoices('5', '6', '7', '8'),
  },
  {
    key: 'dlssPreset',
    label: 'DLSS model preset',
    description: 'Changes how DLSS rebuilds the image. Leave on Auto if unsure.',
    control: 'select',
    choices: [['default', 'Game default (K)'], ...pairChoices('M', 'L', 'K', 'J', 'E', 'D', 'C', 'B', 'A')],
  },
  {
    key: 'dlssInt8',
    label: 'DLSS INT8 Acceleration (RTX 20/30)',
    description: 'Speeds up DLSS on RTX 20 and 30 series cards. Replaces the frame generation unlocker when active.',
    control: 'select',
    choices: [
      ['off', 'Off (Stock FP16)'],
      ['auto-precision', 'Auto · Precision (INT8)'],
      ['auto-performance', 'Auto · Performance (INT8 2:4)'],
      ['m-int8', 'Preset M · Precision (INT8)'],
      ['m-perf', 'Preset M · Performance (INT8 2:4)'],
      ['l-int8', 'Preset L · Precision (INT8)'],
      ['l-perf', 'Preset L · Performance (INT8 2:4)'],
    ],
  },
  {
    key: 'mipBias',
    label: 'Texture Mip Bias',
    description: 'Lower values sharpen textures but may cause shimmer.',
    control: 'decimal',
    placeholder: 'Auto',
  },
  {
    key: 'streamBudget',
    label: 'Stream Budget',
    description: 'Memory for loading textures and objects.',
    control: 'integer',
    min: 1,
    placeholder: 'Default',
    unit: 'MB',
  },
  {
    key: 'cardBudget',
    label: 'Video memory limit',
    description: 'Limits how much video memory the game can use.',
    control: 'integer',
    min: 1,
    placeholder: 'Default',
    unit: 'MB',
  },
  {
    key: 'keptMipsMb',
    label: 'Texture cache',
    description: 'Keeps textures in video memory to reduce reloading. Leave blank for Auto.',
    control: 'integer',
    min: 1,
    placeholder: 'Auto',
    unit: 'MiB',
  },
  {
    key: 'dstorageCacheGb',
    label: 'DirectStorage Cache Cap',
    description: 'Disk space for recently loaded game data.',
    control: 'integer',
    min: 0,
    placeholder: '256',
    unit: 'GB',
  },
  {
    key: 'mfgUnlocker',
    label: 'Custom frame gen unlock DLL',
    description: 'Leave blank to use the built-in file.',
    control: 'dll',
  },
  {
    key: 'ultimateEdition',
    label: 'Ultimate Edition',
    description: 'Enable if you own this edition.',
    control: 'toggle',
  },
  {
    key: 'bonusPack',
    label: 'Bonus content pack',
    description: 'Enable if you own this pack.',
    control: 'toggle',
  },
  {
    key: 'fastShaderMath',
    label: 'Fast shader math',
    description: 'Faster float math in translated shaders (the setup Beer is measured with). Turn it off if you see black or sparkling pixels; shaders are translated again on the next start.',
    control: 'toggle',
  },
  {
    key: 'consoleRtDefaults',
    label: 'Follow the console\'s ray tracing and shadow defaults',
    description: 'Ray tracing and shadow settings left at Default run at what the chosen console runs (Series S or Series X). A value you pick still wins. Off keeps the game\'s own.',
    control: 'toggle',
  },
  {
    key: 'steadyGi',
    label: 'Steady shadows near vehicles',
    description: 'Stops the grainy flicker in the shade beside cars and trucks. Off keeps the game\'s own look. The first start after a change takes a few seconds longer.',
    control: 'toggle',
  },
  {
    key: 'consoleParity',
    label: 'Console parity',
    description: 'Runs the game the way the console does, to compare against it: the game\'s own upscaler, no frame generation, Reflex or mods, console draw distance and traffic, and exact shader math. Slower. Your other choices are kept for when it is off; shaders are translated again on the next start.',
    control: 'toggle',
  },
]

export type KeyStyle = 'smart' | 'simple'

export interface KeybindActionMeta {
  key: string
  label: string
  pad: string
  description: string
  /** The key style a row belongs to: Smart when left out. */
  style?: KeyStyle | 'both'
}

export interface KeybindGroupMeta {
  title: string
  collapsible?: boolean
  actions: KeybindActionMeta[]
}

export const sprintModeOptions: SegmentedOption[] = [
  { value: 'tap', label: 'Tap A' },
  { value: 'holda', label: 'Hold A' },
  { value: 'click', label: 'Click LS' },
  { value: 'hold', label: 'Hold LS' },
]

export const keyStyleOptions: SegmentedOption[] = [
  { value: 'smart', label: 'Smart' },
  { value: 'simple', label: 'Simple' },
]

/** bindings.ini options that read a key by where the player is: the Simple style has none (the wheel's stay). */
export const smartOnlyBindings = new Set(['nativeActions', 'keyboardDriving', 'sprintMode'])

export const promptStyleOptions: SegmentedOption[] = [
  { value: 'auto', label: 'Auto (PC)' },
  { value: 'keys', label: 'PC Keys' },
  { value: 'xbox', label: 'Xbox' },
  { value: 'playstation', label: 'PlayStation' },
]

export const autoCenterOptions: SegmentedOption[] = [
  { value: 'auto', label: 'Auto (1.5s)' },
  { value: 'off', label: 'Off' },
  { value: 'on', label: 'Stock' },
]

/** Actions the game reads one key for (bindings.rs ONE_KEY_ACTIONS). */
export const oneKeyActions = new Set([
  'Headlights',
  'QuickThrow',
  'SwitchShoulder',
  'Dive',
  'VehicleAim',
  'Handbrake',
  'Horn',
  'AircraftYawLeft',
  'AircraftYawRight',
  'RightStickMouse',
])

/** Actions read everywhere: one key on two of them presses both. The others
 *  share keys with these on purpose, each in its own situation (Space is Jump
 *  on foot and Handbrake in a car). */
export const everywhereActions = new Set([
  'MoveUp', 'MoveDown', 'MoveLeft', 'MoveRight', 'Sprint',
  'RT', 'LT', 'A', 'B', 'X', 'Y', 'LB', 'RB', 'LS', 'RS',
  'Menu', 'View', 'DpadUp', 'DpadDown', 'DpadLeft', 'DpadRight',
  'LookUp', 'LookDown', 'LookLeft', 'LookRight',
])

export const keybindGroups: KeybindGroupMeta[] = [
  {
    title: 'Pad buttons',
    actions: [
      { key: 'SimpleA', label: 'A', pad: 'A', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleB', label: 'B', pad: 'B', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleX', label: 'X', pad: 'X', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleY', label: 'Y', pad: 'Y', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleLB', label: 'Left bumper', pad: 'LB', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleRB', label: 'Right bumper', pad: 'RB', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleLT', label: 'Left trigger', pad: 'LT', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleRT', label: 'Right trigger', pad: 'RT', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleLS', label: 'Left stick click', pad: 'LS', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleRS', label: 'Right stick click', pad: 'RS', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleMenu', label: 'Menu (Start)', pad: 'Menu', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleView', label: 'View (Back)', pad: 'View', description: 'Presses this pad button, everywhere.', style: 'simple' },
    ],
  },
  {
    title: 'D-pad',
    actions: [
      { key: 'SimpleDpadUp', label: 'D-pad up', pad: 'D-Up', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleDpadDown', label: 'D-pad down', pad: 'D-Down', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleDpadLeft', label: 'D-pad left', pad: 'D-Left', description: 'Presses this pad button, everywhere.', style: 'simple' },
      { key: 'SimpleDpadRight', label: 'D-pad right', pad: 'D-Right', description: 'Presses this pad button, everywhere.', style: 'simple' },
    ],
  },
  {
    title: 'Sticks',
    actions: [
      { key: 'SimpleMoveUp', label: 'Move forward', pad: 'LS Up', description: 'Pushes this stick direction, everywhere.', style: 'simple' },
      { key: 'SimpleMoveDown', label: 'Move back', pad: 'LS Down', description: 'Pushes this stick direction, everywhere.', style: 'simple' },
      { key: 'SimpleMoveLeft', label: 'Move left', pad: 'LS Left', description: 'Pushes this stick direction, everywhere.', style: 'simple' },
      { key: 'SimpleMoveRight', label: 'Move right', pad: 'LS Right', description: 'Pushes this stick direction, everywhere.', style: 'simple' },
      { key: 'SimpleLookUp', label: 'Look up', pad: 'RS Up', description: 'Pushes this stick direction, everywhere.', style: 'simple' },
      { key: 'SimpleLookDown', label: 'Look down', pad: 'RS Down', description: 'Pushes this stick direction, everywhere.', style: 'simple' },
      { key: 'SimpleLookLeft', label: 'Look left', pad: 'RS Left', description: 'Pushes this stick direction, everywhere.', style: 'simple' },
      { key: 'SimpleLookRight', label: 'Look right', pad: 'RS Right', description: 'Pushes this stick direction, everywhere.', style: 'simple' },
    ],
  },
  {
    title: 'Native PC Actions',
    actions: [
      { key: 'Headlights', label: 'Headlights', pad: 'Native action', description: 'Toggles vehicle headlights without ducking (H by default).' },
      { key: 'QuickThrow', label: 'Quick Throw / Detonate', pad: 'Native action', description: 'Throws equipped throwable while aiming and detonates explosives (G by default).' },
      { key: 'SwitchShoulder', label: 'Swap Camera Shoulder', pad: 'Native action', description: 'Swaps left/right aiming shoulder without jumping (X by default).' },
      { key: 'Dive', label: 'Dive Underwater', pad: 'Native action', description: 'Dives underwater while swimming (Ctrl by default).' },
      { key: 'VehicleAim', label: 'Drive-By Aim', pad: 'Native action', description: 'Aims from cars and boats without braking or opening the Weapon Wheel (RMB by default).' },
      { key: 'Focus', label: 'Focus / Special Ability', pad: 'LS+RS', description: 'Single-button Focus / Special trigger (CapsLock or Mouse4 by default).' },
    ],
  },
  {
    title: 'Vehicles & Aircraft',
    actions: [
      { key: 'Handbrake', label: 'Handbrake', pad: 'Car A', description: 'Car handbrake while driving; Space stays Jump on foot and boats.' },
      { key: 'Horn', label: 'Vehicle Horn', pad: 'Car LS', description: 'Honks while driving. Unbound, the LS keys still honk.' },
      { key: 'AircraftYawLeft', label: 'Aircraft Yaw Left', pad: 'Air X', description: 'Rudder yaw left while flying planes, helicopters, or blimps (Q by default).' },
      { key: 'AircraftYawRight', label: 'Aircraft Yaw Right', pad: 'Air B', description: 'Rudder yaw right while flying planes, helicopters, or blimps (E by default).' },
    ],
  },
  {
    title: 'Movement & Sprint',
    actions: [
      { key: 'MoveUp', label: 'Move Forward / Accelerate', pad: 'LS Up', description: 'Walk, run, or accelerate vehicles forward.' },
      { key: 'MoveDown', label: 'Move Backward / Brake', pad: 'LS Down', description: 'Walk backward or brake/reverse vehicles.' },
      { key: 'MoveLeft', label: 'Move Left / Steer Left', pad: 'LS Left', description: 'Strafe or steer left.' },
      { key: 'MoveRight', label: 'Move Right / Steer Right', pad: 'LS Right', description: 'Strafe or steer right.' },
      { key: 'Sprint', label: 'Auto-Sprint Key (Optional)', pad: 'Sprint', description: 'Optional extra auto-sprint key (Shift already sprints via A on Classic scheme).' },
    ],
  },
  {
    title: 'Combat & Actions',
    actions: [
      { key: 'RT', label: 'Fire / Attack', pad: 'RT', description: 'Primary trigger (shoot on foot, fire in vehicles).' },
      { key: 'LT', label: 'Aim / Brake', pad: 'LT', description: 'Left trigger (aim on foot, cinematic speed down).' },
      { key: 'A', label: 'Run / Sprint / Confirm', pad: 'A', description: 'Hold Shift to run/sprint on Classic scheme; Enter confirms menus.' },
      { key: 'B', label: 'Reload / Cancel / Melee', pad: 'B', description: 'Reload weapon, melee, or go back in menus.' },
      { key: 'X', label: 'Jump / Climb / Boat Jump', pad: 'X', description: 'Jump, climb, boat jump, or Cinematic Auto Drive.' },
      { key: 'Y', label: 'Enter / Exit Vehicle', pad: 'Y', description: 'Enter, hijack, or exit vehicles.' },
      { key: 'LB', label: 'Weapon Wheel', pad: 'LB', description: 'Hold Tab for Weapon Wheel (mouse selects; scroll cycles items).' },
      { key: 'RB', label: 'Cover / Car Fire', pad: 'RB', description: 'Take cover on foot or fire from vehicles.' },
      { key: 'LS', label: 'Crouch / Horn / Gear', pad: 'LS', description: 'Crouch on foot, horn in cars, landing gear in aircraft.' },
      { key: 'RS', label: 'Look Behind', pad: 'RS', description: 'Look behind on foot and in vehicles (C or Middle Click).' },
    ],
  },
  {
    title: 'Menus & D-Pad',
    actions: [
      { key: 'Menu', label: 'Pause Menu', pad: 'Menu', description: 'Opens the game pause menu and map.' },
      { key: 'View', label: 'Map / View', pad: 'View', description: 'Sends the View button to open the map. For Quick Navigation, hold D-Pad Down and press Space to cycle cameras. Press F7 for first-person view.' },
      { key: 'DpadUp', label: 'D-Pad Up / Phone', pad: 'D-Up', description: 'Opens phone / navigates up.' },
      { key: 'DpadDown', label: 'D-Pad Down', pad: 'D-Down', description: 'Hold for Quick Navigation. Press Space while holding to cycle cameras.' },
      { key: 'DpadLeft', label: 'D-Pad Left', pad: 'D-Left', description: 'Left contextual action / radio.' },
      { key: 'DpadRight', label: 'Interact / D-Pad Right', pad: 'D-Right', description: 'Context interact, partner menu, and headlights fallback (E or Right).' },
      { key: 'MenuConfirm', label: 'Confirm in menus', pad: 'Menu A', description: 'Add Space here: it confirms in menus and still only jumps in the world. Works while a game menu or the map is open.' },
    ],
  },
  {
    title: 'Minigame Right-Stick Controls',
    collapsible: true,
    actions: [
      { key: 'RightStickMouse', style: 'both', label: 'Hold for Mouse Right-Stick', pad: '360° RS', description: 'Hold Alt to steer the 360° Right Stick with mouse during hotwiring, lockpicking, or fishing (auto-activates in detected minigames).' },
      { key: 'LookUp', label: 'Right Stick Up', pad: 'RS Up', description: 'Keyboard Right Stick up fallback (I by default).' },
      { key: 'LookDown', label: 'Right Stick Down', pad: 'RS Down', description: 'Keyboard Right Stick down fallback (K by default).' },
      { key: 'LookLeft', label: 'Right Stick Left', pad: 'RS Left', description: 'Keyboard Right Stick left fallback (J by default).' },
      { key: 'LookRight', label: 'Right Stick Right', pad: 'RS Right', description: 'Keyboard Right Stick right fallback (L by default).' },
    ],
  },
]

/* ============================================================================
 * Where every row lives: the sidebar's pages, their sections and the rows in
 * each, by id. A row id is a launch option or settings.ini key (`console`,
 * `upscaler`), a path (`path:gameDir`), a bindings.ini option (`kb:nativeAim`),
 * a key binding (`key:MoveUp`) or one of the launcher's own rows (`customRows`).
 * The search box and the "every row stays reachable" test read this list.
 * ============================================================================ */

export const pages: { id: Tab; label: string }[] = [
  { id: 'Play', label: 'Home' },
  { id: 'Graphics', label: 'Graphics' },
  { id: 'Controls', label: 'Controls' },
  { id: 'Game', label: 'Game' },
  { id: 'Fix', label: 'Fix & update' },
  { id: 'More', label: 'More' },
]

export const moreTabs: { id: MoreTab; label: string }[] = [
  { id: 'launcher', label: 'Launcher' },
  { id: 'advanced', label: 'Advanced' },
  { id: 'log', label: 'Game log' },
]

export interface SectionMeta {
  id: string
  page: Tab
  /** The More page's tab the section is on. */
  more?: MoreTab
  title: string
  rows: string[]
  /** Drawn as a group that opens on a click, closed at first. */
  collapsible?: boolean
}

/** Advanced tuning fields moved cleanly out of everyday tabs. */
export const advancedEngineFields: string[] = [
  'fastShaderMath',
  'consoleParity',
  'dlssPreset',
  'dlssInt8',
  'upscaler_sharpener',
  'asyncCompute',
  'lazyPipelines',
  'subrenderWorkers',
  'preloadThreads',
  'mipBias',
  'streamBudget',
  'cardBudget',
  'keptMipsMb',
  'dstorageCacheGb',
  'scaling_mode',
  'taa',
  'motion_blur_limit',
  'motion_blur_scale',
  'sync_interval',
]

export const pathRowKeys: (keyof Paths)[] = ['gameDir', 'beerExe', 'dataDir', 'cacheDir', 'bindings', 'shaderReplace']

export const sections: SectionMeta[] = [
  {
    id: 'display',
    page: 'Graphics',
    title: 'Display',
    rows: ['console', 'consoleRtDefaults', 'display_mode', 'resolution', 'ultrawide', 'hdr', 'hdr_tonemap', 'vsync', 'allowTearing', 'frame_rate', 'framePacing', 'frameCapShown', 'gamma'],
  },
  {
    id: 'quality',
    page: 'Graphics',
    title: 'Image quality',
    rows: [
      'upscaler', 'upscaler_mode', 'ray_reconstruction', 'neural_rendering', 'neural_rendering_scale',
      'upscaler_sharpening', 'frame_generation', 'frame_generator', 'useMfgUnlocker', 'reflex', 'frame_warp',
      'frame_warp_reach', 'texture_detail', 'steadyGi',
    ],
  },
  {
    id: 'effects',
    page: 'Graphics',
    title: 'Effects & world',
    rows: [
      'color_filter', 'motion_blur', 'depth_of_field', 'vignette', 'aim_vignette', 'dark_edges', 'heat_haze',
      'draw_scale', 'crowd_density', 'traffic_density', 'first_person', 'first_person_fov',
    ],
  },
  { id: 'onscreen', page: 'Graphics', title: 'On-screen info', rows: ['perfOverlay', 'perfCorner', 'panel_scale', 'perf_alerts', 'hidePipelineBanner', 'recordMetrics'] },
  { id: 'play-style', page: 'Controls', title: 'How you play', rows: ['input', 'trueKeys', 'kb:keyStyle', 'kb:prompts'] },
  {
    id: 'mouse',
    page: 'Controls',
    title: 'Mouse & aim',
    rows: [
      'kb:nativeAim', 'kb:aimSensitivity', 'kb:sensitivity', 'kb:invertY', 'kb:menuMouse', 'kb:wheelWeaponSwitch',
      'kb:wheelZoom', 'kb:nativeActions', 'kb:keyboardDriving', 'kb:vehicleAutoCenter', 'kb:sprintMode', 'analog_triggers',
      'pad_layout',
    ],
  },
  {
    id: 'sticks',
    page: 'Controls',
    title: 'Controller sticks',
    rows: ['left_stick_sensitivity', 'left_stick_curve', 'right_stick_sensitivity', 'right_stick_curve'],
  },
  { id: 'dualsense', page: 'Controls', title: 'DualSense Controller', rows: ['dsTriggers', 'dsTriggerStrength', 'dsLightbar', 'dsHaptics'] },
  { id: 'keys', page: 'Controls', title: 'Key bindings', rows: ['kb:file'] },
  ...keybindGroups.map((group, index) => ({
    id: 'keys-' + index,
    page: 'Controls' as Tab,
    title: group.title,
    rows: group.actions.map(action => 'key:' + action.key),
    collapsible: true,
  })),
  { id: 'content', page: 'Game', title: 'Content', rows: ['ultimateEdition', 'bonusPack'] },
  { id: 'weather', page: 'Game', title: 'Weather', rows: ['weather', 'weatherVariance', 'rain_fix'] },
  { id: 'trainer', page: 'Game', title: 'Trainer menu', rows: ['trainer', 'trainer:menuKey', 'trainer:listKey'] },
  { id: 'language', page: 'Game', title: 'Language & intro movies', rows: ['gameLanguage', 'skipIntro'] },
  { id: 'saves', page: 'Game', title: 'Saves', rows: ['saves:backup', 'saves:restore', 'saves:folder', 'saves:screenshots', 'saves:other'] },
  { id: 'pc', page: 'Fix', title: 'PC Setup', rows: ['fix:pc'] },
  { id: 'downloads', page: 'Fix', title: 'Downloads', rows: ['fix:downloads'] },
  {
    id: 'launcher',
    page: 'More',
    more: 'launcher',
    title: 'Launcher',
    rows: ['launcher:language', 'launcher:uiScale', 'launcher:theme', 'launcher:palette', 'autoMinimize', 'launcher:shortcut'],
  },
  { id: 'versions', page: 'More', more: 'launcher', title: 'Beer versions', rows: ['versions:switch'] },
  { id: 'help', page: 'More', more: 'launcher', title: 'Help', rows: ['help:saveLogs', 'help:licenses'] },
  { id: 'engine', page: 'More', more: 'advanced', title: 'Engine tuning', rows: advancedEngineFields },
  { id: 'paths', page: 'More', more: 'advanced', title: 'Paths', rows: [...pathRowKeys.map(key => 'path:' + key), 'cleanCache', 'nvprofile'] },
  { id: 'linux', page: 'More', more: 'advanced', title: 'Linux runner', rows: ['linux:runner', 'linux:proton', 'linux:wine', 'linux:prefix'] },
  { id: 'overrides', page: 'More', more: 'advanced', title: 'Overrides', rows: ['mfgUnlocker'] },
  { id: 'raw', page: 'More', more: 'advanced', title: 'Raw engine settings', rows: ['raw'] },
  { id: 'log', page: 'More', more: 'log', title: 'Game log', rows: ['log'] },
]

/** The section a row lives in. */
export function sectionOf(row: string): SectionMeta | undefined {
  return sections.find(section => section.rows.includes(row))
}

/** Plainer names for rows whose settings.ini or launch option name is technical. */
export const rowLabels: { key: string; label: string }[] = [
  { key: 'upscaler', label: 'Upscaling (DLSS)' },
  { key: 'upscaler_mode', label: 'Upscaling quality' },
  { key: 'upscaler_sharpening', label: 'Sharpening' },
  { key: 'frame_generation', label: 'Smoother motion (frame generation)' },
  { key: 'frame_generator', label: 'Frame generation type' },
  { key: 'useMfgUnlocker', label: 'Frame generation on RTX 20–40' },
  { key: 'hidePipelineBanner', label: 'Hide shader progress' },
  { key: 'dsTriggers', label: 'Adaptive triggers' },
  { key: 'dsHaptics', label: 'Haptics (USB)' },
]

/** The launcher's own rows (not a launch option or settings.ini key): their name and line. */
export const customRows: { key: string; label: string; description: string }[] = [
  { key: 'kb:keyStyle', label: 'Key style', description: 'Use Simple if the game is not on its Classic controller scheme. Smart: keys by where you are. Simple: each key is one pad button.' },
  { key: 'kb:prompts', label: 'On-Screen Button Prompts', description: 'Shows PC keyboard key caps matching your bindings.ini, PlayStation symbols, or Xbox icons (applies on next launch).' },
  { key: 'kb:nativeAim', label: 'Raw mouse aim (1:1)', description: 'Hooks the game camera for raw 1:1 mouse input without stick acceleration.' },
  { key: 'kb:aimSensitivity', label: 'Mouse aim sensitivity', description: 'Radians per mouse count when Native 1:1 Aim is enabled (default 0.0015).' },
  { key: 'kb:sensitivity', label: 'Stick Look Sensitivity', description: 'Fallback right-stick deflection per pixel when Native Aim is off or in weapon wheel (default 0.135).' },
  { key: 'kb:invertY', label: 'Invert Y-Axis', description: 'Swaps vertical up and down look direction for 1:1 mouse aim.' },
  { key: 'kb:menuMouse', label: 'Menu & Map Mouse Cursor', description: 'Enables hover selection, left/right click, wheel scroll, and map dragging with the mouse.' },
  { key: 'kb:wheelWeaponSwitch', label: 'Scroll-Wheel Weapon Switch', description: 'Scroll wheel cycles weapons on foot and items inside the Weapon Wheel (Map zoom and Menus unaffected).' },
  { key: 'kb:wheelZoom', label: 'Scroll-Wheel Scope Zoom', description: 'Through a scope the scroll wheel zooms (up in, down out) and the weapon stays.' },
  { key: 'kb:nativeActions', label: 'Extra PC actions', description: 'Use the game’s keyboard controls for driving and other actions.' },
  { key: 'kb:keyboardDriving', label: 'Keyboard driving & flying', description: 'W/S gas & brake, Space handbrake (cars) / boat jump (boats) / Auto Drive (Cinematic), Q/E aircraft yaw. F5 toggles off live.' },
  { key: 'kb:vehicleAutoCenter', label: 'Vehicle Camera Auto-Center', description: 'Auto holds the camera free for 1.5s after mouse motion (classic PC feel). F8 cycles live in-game.' },
  { key: 'kb:sprintMode', label: 'Sprint Mode', description: 'Only used if you bind an extra Auto-Sprint key (Shift already sprints on Classic via A).' },
  { key: 'kb:file', label: 'Mouse & Keyboard Bindings', description: 'Click any binding to rebind with keyboard, mouse buttons (LMB–MB5), or scroll wheel. Esc cancels capture.' },
  { key: 'saves:backup', label: 'Your saves', description: 'Export makes one .zip of every save, to keep or move to another PC. Import restores one; your current saves are backed up first.' },
  {
    key: 'versions:switch',
    label: 'Switch version',
    description: 'Versions kept in the versions folder beside beer.exe. Switching keeps the version you leave, your settings and a backup of your saves.',
  },
  { key: 'saves:restore', label: 'Save backups', description: 'Beer keeps a copy of your saves before every import, restore and update. Restore one to go back to it; the saves it replaces are kept too.' },
  { key: 'saves:folder', label: 'Save folder', description: 'Open the save folder' },
  { key: 'saves:screenshots', label: 'Photos', description: 'Photos you take in the game’s photo mode are saved here as PNG files.' },
  { key: 'trainer:menuKey', label: 'Menu key', description: 'Opens the trainer menu in the game.' },
  { key: 'trainer:listKey', label: 'Module list key', description: 'Opens the list of the menu’s modules.' },
  { key: 'saves:other', label: 'Coming from another install?', description: 'Bring your story saves over. Your current Beer saves are backed up first, never deleted.' },
  { key: 'fix:pc', label: 'PC Setup', description: 'Check your PC for common problems.' },
  { key: 'fix:downloads', label: 'Downloads', description: 'Each file comes from its official source, is checked against a known SHA-256 and is placed where Beer loads it.' },
  { key: 'launcher:language', label: 'Launcher Language', description: 'System Default follows Windows.' },
  { key: 'launcher:uiScale', label: 'Interface size', description: 'Auto scales text and controls to fit the window.' },
  { key: 'launcher:theme', label: 'Color Theme', description: 'Changes colors in the launcher and game overlays.' },
  { key: 'launcher:palette', label: 'Palette Studio', description: 'Customize individual colors.' },
  { key: 'launcher:shortcut', label: 'Desktop shortcut', description: 'Start Beer from the desktop. Use the Beer icon, or pick your own .ico file.' },
  { key: 'help:saveLogs', label: 'Save logs', description: 'Save the logs as one file to share when you report a problem' },
  { key: 'help:licenses', label: 'Licenses', description: 'Each project keeps its own license; the texts are in the licenses folder.' },
  { key: 'nvprofile', label: 'NVIDIA Driver Shader Profile', description: 'Changes NVIDIA driver settings. May ask for administrator approval.' },
  { key: 'linux:runner', label: 'Runner', description: 'Proton runs Beer through umu-launcher. Wine uses your own Wine and prefix.' },
  { key: 'linux:proton', label: 'Proton folder', description: 'Empty: the newest GE-Proton or Proton Experimental.' },
  { key: 'linux:wine', label: 'Wine program', description: 'Empty: wine on your PATH.' },
  { key: 'linux:prefix', label: 'Wine prefix', description: 'Empty: one prefix for each runner in ~/.local/share/beer.' },
  { key: 'raw', label: 'Raw engine settings', description: "These change the game's own settings directly. Most are untested on PC: change them only if you know what they do." },
  { key: 'log', label: 'Game log', description: 'Output of the game and of Prepare Shaders.' },
]

/** Extra words the search box finds a row by (English; labels are matched in both languages). */
export const rowWords: Record<string, string> = {
  'linux:runner': 'linux proton wine umu steam deck',
  cleanCache: 'cache clean shaders disk space free',
  frame_rate: 'fps frame rate cap limit 30 60',
  color_filter: 'color colour filter tint warm yellow green grade grading temperature',
  framePacing: 'fps frame pacing smooth cap uncapped stutter',
  frameCapShown: 'fps shown cap limit frame generation refresh',
  perfOverlay: 'fps frame rate counter overlay f9',
  perfCorner: 'fps frame rate counter corner position',
  panel_scale: 'fps overlay f9 size scale text bigger smaller 4k',
  perf_alerts: 'memory vram ram pagefile alert warning limiter advisor bottleneck',
  left_stick_sensitivity: 'controller pad gamepad stick sensitivity speed walk drive steer',
  left_stick_curve: 'controller pad gamepad stick curve quadratic linear response deadzone',
  right_stick_sensitivity: 'controller pad gamepad stick sensitivity camera look aim speed',
  right_stick_curve: 'controller pad gamepad stick curve quadratic linear response aim',
  first_person: 'first person fpp camera view f7',
  first_person_fov: 'first person fov field of view camera zoom wide f7',
  upscaler: 'dlss fsr xess upscaler upscaling taau',
  upscaler_mode: 'dlss dlaa quality performance balanced',
  ray_reconstruction: 'dlss rr ray reconstruction',
  neural_rendering: 'dlss 5 nr neural rendering opennr rtx',
  neural_rendering_scale: 'dlss 5 nr neural rendering resolution scale dlaa native quality balanced performance',
  frame_warp: 'reflex 2 frame warp latewarp latency aim camera rtx',
  frame_warp_reach: 'reflex 2 frame warp reach degrees edge',
  frame_generation: 'fg frame generation fps smooth dlss fsr',
  frame_generator: 'fg frame generation dlss fsr xess',
  useMfgUnlocker: 'fg frame generation unlock mfg rtx',
  dlssPreset: 'dlss preset model',
  dlssInt8: 'dlss int8 rtx 20 30',
  ultimateEdition: 'ultimate edition dlc content owned',
  bonusPack: 'bonus pack dlc content owned',
  consoleParity: 'console parity xbox compare exact vanilla original',
  consoleRtDefaults: 'console series s x ray tracing rt shadows defaults bvh quality',
  steadyGi: 'shadow shade grain grainy flicker noise car vehicle truck indirect light gi steady',
  hdr_tonemap: 'hdr tone mapper tonemap renodx renodrt aces dice reinhard psychov brightness peak nits',
  weather: 'weather rain storm varied fix chapters',
  weatherVariance: 'weather variety varied rain storm',
  rain_fix: 'rain fix weather wet storm drizzle showers falling',
  analog_triggers: 'mouse analog triggers pressure drill safe gym workout lt rt',
  pad_layout: 'keyboard keys follow game controller layout standard classic alternate prompts caps',
  input: 'keyboard mouse controller gamepad xbox playstation prompts',
  trueKeys: 'keyboard mouse truekeys native',
  'kb:keyStyle': 'keyboard mouse keys style simple smart classic standard scheme layout pad buttons',
  'key:MenuConfirm': 'space confirm menu enter select jump',
  'kb:prompts': 'prompts buttons icons keyboard xbox playstation',
  'kb:nativeAim': 'mouse aim raw 1:1',
  'kb:aimSensitivity': 'mouse sensitivity aim',
  'kb:sensitivity': 'mouse stick sensitivity look',
  'kb:file': 'keyboard keys bindings rebind bindings.ini',
  'saves:backup': 'saves save backup import export zip',
  'saves:restore': 'saves save backup backups restore undo previous older',
  'versions:switch': 'version versions rollback roll back downgrade older previous switch install',
  'saves:folder': 'saves save folder open',
  'saves:screenshots': 'photos photo mode screenshots pictures png capture folder',
  'saves:other': 'saves save import other install',
  trainer: 'trainer menu mods cheats extras',
  'trainer:menuKey': 'trainer menu key open',
  'trainer:listKey': 'trainer module list key',
  'fix:downloads': 'downloads runtimes dlss streamline agility sdl xess install',
  'fix:pc': 'pc setup check driver pagefile nvidia heap texpack texture tables',
  'launcher:language': 'language translation',
  'launcher:theme': 'theme colors dark light',
  gameLanguage: 'language subtitles text',
  skipIntro: 'intro movies logos skip',
  'path:gameDir': 'game folder path',
  'path:dataDir': 'data folder saves path',
  'help:licenses': 'license licenses legal gpl version',
  log: 'console log output',
  console: 'series s x profile vram',
}

export const bindingDefaults = {
  sensitivity: 0.135,
  nativeAim: true,
  aimSensitivity: 0.0015,
  invertY: false,
  menuMouse: true,
  prompts: 'auto',
  keyboardDriving: true,
  vehicleAutoCenter: 'auto',
  nativeActions: true,
  wheelWeaponSwitch: true,
  wheelZoom: true,
  sprintMode: 'tap',
  keyStyle: 'smart',
} as const

/** bindings.ini's default keys (bindings.rs `Bindings::default`), for the rows' Reset. */
export const defaultKeys: Record<string, string[]> = {
  MoveUp: ['W'], MoveDown: ['S'], MoveLeft: ['A'], MoveRight: ['D'], Sprint: [], RT: ['Mouse1'], LT: ['Mouse2'],
  A: ['Shift', 'Enter'], B: ['R', 'Backspace'], X: ['Space', 'X'], Y: ['F'], LB: ['Tab'], RB: ['Q', 'Mouse5'],
  LS: ['Ctrl'], RS: ['C', 'Mouse3'], Menu: ['Esc'], View: ['V'], DpadUp: ['Up'], DpadDown: ['Down'],
  DpadLeft: ['Left'], DpadRight: ['E', 'Right'], Headlights: ['H'], QuickThrow: ['G'], SwitchShoulder: ['X'],
  Dive: ['Ctrl'], VehicleAim: ['Mouse2'], Handbrake: ['Space'], Horn: [], AircraftYawLeft: ['Q'], AircraftYawRight: ['E'],
  Focus: ['CapsLock', 'Mouse4'], RightStickMouse: ['Alt'], LookUp: ['I'], LookDown: ['K'], LookLeft: ['J'], LookRight: ['L'],
  MenuConfirm: [],
  SimpleA: ['Enter', 'Space'], SimpleB: ['Backspace'], SimpleX: ['X'], SimpleY: ['Y'], SimpleLB: ['Q'], SimpleRB: ['E'], SimpleLT: ['Z', 'Mouse2'], SimpleRT: ['C', 'Mouse1'], SimpleLS: ['F', 'Shift'], SimpleRS: ['H', 'Mouse3'], SimpleMenu: ['Esc'], SimpleView: ['Tab'], SimpleDpadUp: ['Up'], SimpleDpadDown: ['Down'], SimpleDpadLeft: ['Left'], SimpleDpadRight: ['Right'], SimpleMoveUp: ['W'], SimpleMoveDown: ['S'], SimpleMoveLeft: ['A'], SimpleMoveRight: ['D'], SimpleLookUp: ['I'], SimpleLookDown: ['K'], SimpleLookLeft: ['J'], SimpleLookRight: ['L'],
}

/** Friendly player-facing description overrides for common settings.ini fields. */
export const friendlyDescriptions: Record<string, string> = {
  display_mode: 'Press Alt+Enter to switch between windowed and borderless.',
  hdr: 'Turn on HDR in Windows first. Restart the game to apply.',
  hdr_tonemap: 'Off keeps the game\'s own HDR picture. Another tone mapper fits highlights to your display\'s peak brightness. Restart the game after turning it on.',
  resolution: 'Higher resolutions look sharper and use more video memory.',
  panel_scale: 'Makes the F9 performance overlay larger or smaller. Too large for the screen, it shrinks to fit.',
  rain_fix: 'Rainy weather in free roam really rains. Missions and cutscenes keep their own weather. "Test: rain now" makes it rain to check it on a dry day.',
  left_stick_sensitivity: 'How far a push of the left stick moves and steers you. Only in gameplay; menus keep the full stick.',
  left_stick_curve: 'Quadratic makes small moves gentler and keeps the full push.',
  right_stick_sensitivity: 'How fast the right stick turns the camera. Only in gameplay; menus keep the full stick.',
  right_stick_curve: 'Quadratic makes small moves gentler for finer aim, and keeps the full push.',
  first_person: 'Plays from the character\'s eyes, on foot and while driving. F7 switches it in the game.',
  first_person_fov: 'How wide the first-person view is, 70 to 120 degrees. Aiming and zoom keep working.',
  perf_alerts: 'Warns in the game when video memory or RAM runs out, and says which setting helps. F9 and F10 show what limits your FPS.',
  frame_rate: 'Limits FPS for steadier motion.',
  upscaler: 'Boosts FPS by rendering fewer pixels.',
  upscaler_mode: 'Choose Quality for detail, Performance for speed or DLAA for native resolution.',
  ray_reconstruction: 'Uses DLSS to reduce noise in reflections and lighting.',
  neural_rendering: 'Experimental DLSS 5 image boost for RTX 20–50. Costs FPS and video memory.',
  analog_triggers: 'Smooth trigger pressure in safe drills while a mouse button is held. U / O hold half pressure; 7 8 / 9 0 adjust it.',
  pad_layout: "Smart keys and their key caps follow the game's controller layout, on foot and while driving.",
  neural_rendering_scale: 'In lower modes, the model processes fewer pixels, but lighting and fine detail may look softer. Display resolution stays the same.',
  upscaler_sharpening: 'Adjusts edge sharpness after upscaling.',
  upscaler_sharpener: 'RCAS reduces halos. CAS brings out fine detail.',
  frame_generation: 'Adds extra frames for smoother motion.',
  frame_generator: 'DLSS needs an RTX card. FSR works on most GPUs.',
  reflex: 'Reduces the delay between input and what you see.',
  frame_warp: 'Turns the 3D picture to your latest aim just before it is shown, leaving the HUD in place. Experimental and off by default. Needs an NVIDIA RTX card, an upscaler and the Reflex 2 Frame Warp download under Downloads. Works alone or with DLSS frame generation, not with FSR or XeSS frame generation.',
  frame_warp_reach: 'How far Frame Warp may turn each frame. The default of 1.9° keeps NVIDIA’s cleanest result; higher values can smear the screen edges.',
  texture_detail: 'Lower this if you run out of video memory.',
  motion_blur: 'Blurs movement to make it look smoother.',
  color_filter: 'The warm yellow-green tint the game was made with. On (the default) keeps it; Off takes it off. Changes at once, in the game too (F10).',
  depth_of_field: 'Blurs objects outside the focus area.',
  vignette: 'Darkens the corners of the screen.',
  aim_vignette: 'Darkens corners when aiming or driving fast.',
  dark_edges: 'Turn back on if you see blocky edges.',
  heat_haze: 'Adds a shimmer above hot surfaces.',
  draw_scale: 'Lower this to show fewer distant objects and improve FPS.',
  crowd_density: 'Fewer pedestrians can improve FPS in busy areas.',
  traffic_density: 'Fewer vehicles can improve FPS in busy areas.',
  gamma: 'Adjusts brightness in shadows and midtones.',
  scaling_mode: 'Sets the render resolution when upscaling is off.',
  taa: 'Smooths jagged edges over several frames.',
  motion_blur_limit: 'Limits how far moving objects blur.',
  motion_blur_scale: 'Adjusts the strength of motion blur.',
  sync_interval: 'How many screen refreshes each frame stays visible.',
}

export interface SegmentedOption {
  value: string
  label: string
  matches?: string[]
  disabled?: boolean
  title?: string
}

export const segmentedTitleControls: Record<string, SegmentedOption[]> = {
  display_mode: [
    { value: 'default', label: 'Borderless', matches: ['default', 'borderless'] },
    { value: 'windowed', label: 'Windowed' },
  ],
  hdr: [
    { value: 'off', label: 'Off', matches: ['default', 'off'] },
    { value: 'on', label: 'On' },
  ],
  frame_rate: [
    { value: 'default', label: 'Auto' },
    { value: '20', label: '20' },
    { value: '30', label: '30' },
    { value: '40', label: '40' },
    { value: '60', label: '60' },
  ],
  upscaler: [
    { value: 'default', label: 'Auto' },
    { value: 'off', label: 'Game Default (TAAU)' },
    { value: 'dlss', label: 'DLSS' },
    { value: 'fsr', label: 'FSR' },
    { value: 'xess', label: 'XeSS' },
  ],
  ray_reconstruction: [
    { value: 'off', label: 'Off', matches: ['default', 'off'] },
    { value: 'on', label: 'On' },
  ],
  neural_rendering: [
    { value: 'off', label: 'Off', matches: ['default', 'off'] },
    { value: 'on', label: 'On' },
  ],
  color_filter: [
    // On (the game's own look) is the default; Off takes the tint off.
    { value: 'off', label: 'Off' },
    { value: 'on', label: 'On', matches: ['default', 'on'] },
  ],
  analog_triggers: [
    // The game's default is on (as launched).
    { value: 'off', label: 'Off' },
    { value: 'default', label: 'On', matches: ['default', 'on'] },
  ],
  pad_layout: [
    { value: 'off', label: 'Off', matches: ['default', 'off'] },
    { value: 'on', label: 'On' },
  ],
  neural_rendering_scale: [
    { value: 'default', label: 'Native / DLAA', matches: ['default', 'native'] },
    { value: 'ultra quality', label: 'Ultra Quality' },
    { value: 'quality', label: 'Quality' },
    { value: 'balanced', label: 'Balanced' },
    { value: 'performance', label: 'Performance' },
    { value: 'ultra performance', label: 'Ultra Performance' },
  ],
  frame_warp: [
    { value: 'off', label: 'Off', matches: ['default', 'off'] },
    { value: 'on', label: 'On' },
  ],
  frame_warp_reach: [
    { value: '1.0', label: '1.0°' },
    { value: '1.5', label: '1.5°' },
    { value: 'default', label: '1.9°', matches: ['default', '1.9'] },
    { value: '2.5', label: '2.5°' },
    { value: '3.0', label: '3.0°' },
    { value: '4.0', label: '4.0°' },
  ],
  upscaler_sharpener: [
    { value: 'default', label: 'RCAS', matches: ['default', 'rcas'] },
    { value: 'cas', label: 'CAS' },
  ],
  frame_generation: [
    { value: 'default', label: 'Off', matches: ['default', 'off'] },
    { value: '2x', label: '2×' },
    { value: '3x', label: '3×' },
    { value: '4x', label: '4×' },
  ],
  frame_generator: [
    { value: 'default', label: 'Auto' },
    { value: 'dlss', label: 'DLSS' },
    { value: 'fsr', label: 'FSR' },
    { value: 'xess', label: 'XeSS' },
  ],
  reflex: [
    { value: 'default', label: 'Auto' },
    { value: 'off', label: 'Off' },
    { value: 'on', label: 'On' },
    { value: 'boost', label: 'Boost' },
  ],
  texture_detail: [
    { value: 'default', label: 'Full', matches: ['default', 'full'] },
    { value: '1 level down', label: '−1 Level' },
    { value: '2 levels down', label: '−2 Levels' },
  ],
  taa: [
    { value: 'default', label: 'Auto' },
    { value: '0', label: 'Off (0)' },
    { value: '1', label: '1' },
    { value: '2', label: '2' },
  ],
  motion_blur: [
    { value: 'default', label: 'Auto' },
    { value: 'off', label: 'Off' },
    { value: 'on', label: 'On' },
  ],
}

export function isBinarySwitchDef(def: Definition): boolean {
  return def.choices.length === 2 && def.choices[0] === 'off' && def.choices[1] === 'on'
}

export function advancedGroup({ key }: Definition): string {
  if (key.includes('shadow') || key.startsWith('rt_') || key === 'bvh_quality') return 'Shadows & Ray Tracing'
  if (
    /(lighting|illumination|transmission|subsurface|volumetrics|lens_flares|timecycle)/.test(key) &&
    !key.startsWith('water_')
  ) {
    return 'Lighting & Global Illumination'
  }
  if (/(water|mirror|reflection|ssro)/.test(key)) return 'Water & Reflections'
  if (key.startsWith('vehicle_') || key.startsWith('ped_')) return 'World, Vehicles & Peds'
  if (/(lod|texture|tex_|mip|cull|imposter)/.test(key) && !key.startsWith('weapon_')) return 'LOD & Streaming'
  return 'World, Vehicles & Peds'
}

export const advancedGroups = [
  'Shadows & Ray Tracing',
  'Lighting & Global Illumination',
  'Water & Reflections',
  'LOD & Streaming',
  'World, Vehicles & Peds',
]

export const runtimeHighlights: Record<string, string> = {
  agility: 'Core D3D12',
  sdl: 'Window & Input',
  dlss: 'RTX Upscaling',
  'dlss-rr': 'RTX Ray Reconstruction',
  'dlss-nr': 'RTX 50 Neural Rendering',
  'dlss-nr-compat': 'RTX 20/30/40 Neural Rendering',
  'dlss-latewarp': 'RTX Reflex 2 Frame Warp',
  'dlss-int8': 'RTX 20/30 INT8 Acceleration',
  fsr: 'Universal FSR',
  xess: 'Intel XeSS SR + FG',
  streamline: 'DLSS Frame Gen + Reflex',
  mfg: 'RTX 20/30/40 DLSS FG Unlocker',
}

/* Crisp 1.5px stroke monochrome SVG icons (100% inline, CSP 'self' compliant) */
export const icons = {
  setup: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 1.8 13.2 4v3.6c0 3.1-2.2 5.6-5.2 6.6-3-1-5.2-3.5-5.2-6.6V4L8 1.8Z"/><path d="m5.6 8 1.7 1.7 3.2-3.4"/></svg>`,
  brand: `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" aria-hidden="true"><rect x="3" y="3" width="18" height="18" rx="3"/><path d="M7.5 7.5 12 16.5l4.5-9" stroke-linecap="round" stroke-linejoin="round"/></svg>`,
  play: `<svg viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><path d="M4.2 2.8a.6.6 0 0 1 .9-.52l8.1 4.8a.6.6 0 0 1 0 1.04l-8.1 4.8a.6.6 0 0 1-.9-.52V2.8Z"/></svg>`,
  stop: `<svg viewBox="0 0 16 16" fill="currentColor" aria-hidden="true"><rect x="3.5" y="3.5" width="9" height="9" rx="1.2"/></svg>`,
  shaders: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 2.2 13.5 5.4v5.2L8 13.8 2.5 10.6V5.4L8 2.2Z"/><path d="M2.5 5.4 8 8.6l5.5-3.2M8 8.6v5.2"/></svg>`,
  settings: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" aria-hidden="true"><path d="M2.5 4.2h11M2.5 8h11M2.5 11.8h11"/><circle cx="5.5" cy="4.2" r="1.5" fill="var(--bg-elevated)"/><circle cx="10.5" cy="8" r="1.5" fill="var(--bg-elevated)"/><circle cx="6.8" cy="11.8" r="1.5" fill="var(--bg-elevated)"/></svg>`,
  runtimes: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 2 13.5 5 8 8 2.5 5 8 2Z"/><path d="M2.5 8 8 11l5.5-3"/><path d="M2.5 11 8 14l5.5-3"/></svg>`,
  console: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="2.5" width="12" height="11" rx="1.8"/><path d="M4.8 6.4 7 8.4l-2.2 2M8.4 10.4h2.8"/></svg>`,
  palette: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" aria-hidden="true"><circle cx="8" cy="8" r="5.8"/><path d="M8 2.2a5.8 5.8 0 0 1 0 11.6V2.2Z" fill="currentColor"/></svg>`,
  search: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" aria-hidden="true"><circle cx="7.2" cy="7.2" r="4.5"/><path d="m10.8 10.8 2.8 2.8"/></svg>`,
  revert: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 5.5H10a3.5 3.5 0 1 1 0 7H6.5"/><path d="M6.2 3.2 3.8 5.5l2.4 2.3"/></svg>`,
  folder: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2 4.2A1.2 1.2 0 0 1 3.2 3h3l1.3 1.5h5.3A1.2 1.2 0 0 1 14 5.7v6.1a1.2 1.2 0 0 1-1.2 1.2H3.2A1.2 1.2 0 0 1 2 11.8V4.2Z"/></svg>`,
  copy: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="1.2"/><path d="M10.5 5.5V3.7A1.2 1.2 0 0 0 9.3 2.5H3.7a1.2 1.2 0 0 0-1.2 1.2v5.6a1.2 1.2 0 0 0 1.2 1.2h1.8"/></svg>`,
  check: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m3.5 8.4 3 3 6-6.4"/></svg>`,
  shieldCheck: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 2 13 4v4c0 3.1-2.1 5.1-5 6-2.9-.9-5-2.9-5-6V4l5-2Z"/><path d="m5.8 8.1 1.5 1.5 3.1-3.3"/></svg>`,
  chevron: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m4.5 6.2 3.5 3.6 3.5-3.6"/></svg>`,
  close: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" aria-hidden="true"><path d="m4.2 4.2 7.6 7.6M11.8 4.2l-7.6 7.6"/></svg>`,
  spark: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 2.2v11.6M2.2 8h11.6M4.2 4.2l7.6 7.6M11.8 4.2l-7.6 7.6"/></svg>`,
  refresh: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M13 8a5 5 0 1 1-1.3-3.4L13 6"/><path d="M13 2.8V6H9.8"/></svg>`,
  download: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 2.5v7.8M5 7.5 8 10.6l3-3.1M3 13h10"/></svg>`,
  upload: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 10.5V2.7M5 5.6 8 2.5l3 3.1M3 13h10"/></svg>`,
  info: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" aria-hidden="true"><circle cx="8" cy="8" r="5.8"/><path d="M8 7.3v3.5"/><circle cx="8" cy="5.1" r=".6" fill="currentColor" stroke="none"/></svg>`,
  arrowRight: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3.5 8h9M8.8 4.2 12.5 8l-3.7 3.8"/></svg>`,
  chat: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M1.8 3.6A1.4 1.4 0 0 1 3.2 2.2h6.2a1.4 1.4 0 0 1 1.4 1.4v3.8a1.4 1.4 0 0 1-1.4 1.4H5.6L3.2 10.6V8.8A1.4 1.4 0 0 1 1.8 7.4V3.6Z"/><path d="M12.6 5.6h.2a1.4 1.4 0 0 1 1.4 1.4v3.6a1.4 1.4 0 0 1-1.4 1.4v1.8l-2.4-1.8H7.8a1.4 1.4 0 0 1-1.3-.9"/></svg>`,
  globe: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="8" cy="8" r="5.8"/><path d="M2.4 8h11.2"/><path d="M8 2.2c1.6 1.6 2.4 3.6 2.4 5.8S9.6 12.2 8 13.8C6.4 12.2 5.6 10.2 5.6 8S6.4 3.8 8 2.2Z"/></svg>`,
  mug: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 6h7.5v6.5A1.5 1.5 0 0 1 9 14H4.5A1.5 1.5 0 0 1 3 12.5V6Z"/><path d="M10.5 7.2h1.2a1.6 1.6 0 0 1 0 3.2h-1.2"/><path d="M2.6 6a1.8 1.8 0 0 1 1-3.1 2.3 2.3 0 0 1 3.8-.9 2 2 0 0 1 3.4 1.5A1.3 1.3 0 0 1 10.9 6"/><path d="M5.6 8.4v3.2M7.9 8.4v3.2"/></svg>`,
  home: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 7.1 8 2.4l5.5 4.7v5.9a1 1 0 0 1-1 1H9.6v-3.6H6.4V14H3.5a1 1 0 0 1-1-1V7.1Z"/></svg>`,
  external: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M9.2 2.5h4.3v4.3"/><path d="M13.5 2.5 7.6 8.4"/><path d="M11.5 9.6v2.9a1 1 0 0 1-1 1h-7a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1h2.9"/></svg>`,
  chip: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="4" y="4" width="8" height="8" rx="1.4"/><path d="M6.5 1.8V4M9.5 1.8V4M6.5 12v2.2M9.5 12v2.2M1.8 6.5H4M1.8 9.5H4M12 6.5h2.2M12 9.5h2.2"/></svg>`,
  layers: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8 2.2 14 5.4 8 8.6 2 5.4 8 2.2Z"/><path d="m2 8.2 6 3.2 6-3.2"/><path d="m2 10.9 6 3.2 6-3.2"/></svg>`,
  monitor: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="2.8" width="12" height="8.4" rx="1.4"/><path d="M6 13.6h4M8 11.2v2.4"/></svg>`,
  gamepad: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4.6 4.6h6.8a3 3 0 0 1 2.9 2.3l.6 2.7a1.7 1.7 0 0 1-2.9 1.5l-1.5-1.6H5.5L4 11.1a1.7 1.7 0 0 1-2.9-1.5l.6-2.7a3 3 0 0 1 2.9-2.3Z"/><path d="M5.5 6.4v2M4.5 7.4h2"/><circle cx="10.6" cy="6.9" r=".45" fill="currentColor"/><circle cx="11.8" cy="8.1" r=".45" fill="currentColor"/></svg>`,
  winMin: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" aria-hidden="true"><path d="M3.5 8.5h9"/></svg>`,
  winMax: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.35" aria-hidden="true"><rect x="3.5" y="3.5" width="9" height="9" rx="1"/></svg>`,
  winRestore: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.35" aria-hidden="true"><rect x="3.2" y="5" width="7.8" height="7.8" rx="1"/><path d="M5.5 5V3.8a1 1 0 0 1 1-1h5.8a1 1 0 0 1 1 1v5.8a1 1 0 0 1-1 1H11"/></svg>`,
  winClose: `<svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.45" stroke-linecap="round" aria-hidden="true"><path d="m4 4 8 8M12 4l-8 8"/></svg>`,
}

// Mirror the title presets. Runtime eligibility also requires working DLSS and
// verified memory budgets for the output that the game actually creates.
const seriesSNative = new Set(['1280x720', '1280x800', '1664x936', '1680x1050', '1920x1080', '1920x1200', '2560x1440'])

function outputSize(profile: string, resolution: string): string {
  if (resolution !== 'default') return resolution
  return profile === 'series-s' ? '1920x1080' : '3840x2160'
}

export function allowsNative(profile: string, resolution: string, upscaler: string, nvidia: boolean): boolean {
  if (profile !== 'series-s') return true
  return nvidia && (upscaler === 'dlss' || upscaler === 'default')
    && seriesSNative.has(outputSize(profile, resolution))
}

const renderScales = new Map([
  ['default', 0.5], ['native', 1], ['ultra quality', 0.77], ['quality', 2 / 3],
  ['balanced', 0.58], ['performance', 0.5], ['ultra performance', 1 / 3],
])

// Preview the requested size. F9 reports the actual dispatch after any backend fallback.
export function renderDimensions(profile: string, resolution: string, mode: string, upscaler: string, nvidia: boolean): string {
  const output = outputSize(profile, resolution)
  const backend = upscaler === 'default' ? (nvidia ? 'dlss' : 'fsr') : upscaler
  const effective = mode === 'native' && !allowsNative(profile, resolution, upscaler, nvidia) ? 'quality' : mode
  const scale = renderScales.get(effective)
  if (!scale || !/^\d+x\d+$/.test(output) || !['dlss', 'fsr', 'xess'].includes(backend)) return ''
  const unit = backend === 'dlss' && scale === 1 ? 1 : 16
  return output.split('x').map(Number).map(side =>
    Math.max(1, Math.min(Math.floor(side / unit), Math.round(side * Math.fround(scale) / unit))) * unit
  ).join('×')
}

/**
 * Which DLSS 5 Neural Rendering model a card takes: 'blackwell' (GeForce RTX
 * 50 and the RTX PRO Blackwell cards: NVIDIA's signed model), 'legacy'
 * (GeForce RTX 20, 30 and 40, and the RTX A and RTX Ada cards: the openNR
 * build) or null (none). Workstation numbers overlap across architectures,
 * so their full family branding is required. Keep in sync with `card` in
 * crates/beer-gpu/src/dlss/nr/runtime.rs.
 */
export function neuralRenderingCard(gpu: string): 'legacy' | 'blackwell' | null {
  const name = gpu.replace(/\0+$/, '').replace(/[ \t\n\r\f]+/g, ' ').replace(/^ | $/g, '')
  if (!/^(?:NVIDIA )?RTX /i.test(name)) {
    const geforce = /(?:^| )GeForce (.*)$/i.exec(name)
    const model = geforce && /^RTX ([2-5])0[1-9]\d(?:Ti|D)?(?: |$)/i.exec(geforce[1])
    return model ? (model[1] === '5' ? 'blackwell' : 'legacy') : null
  }
  const workstation = name.replace(/^(?:NVIDIA )?RTX /i, '')
  if (/^PRO (?:6000 Blackwell (?:Max-Q )?Workstation|4000 Blackwell SFF) Edition$/i.test(workstation)) return 'blackwell'
  const model = workstation.replace(/ (?:Laptop|Mobile)(?: GPU)?$/i, '')
  if (
    /^(?:A400|A500|A1000(?: 6GB)?|A2000(?: (?:8|12)GB)?|A3000(?: 12GB)?|A4000|A4500|A5000|A5500|A6000)$/i.test(model) ||
    /^(?:2000|3000|3500|4000(?: SFF)?|5000|6000) Ada(?: Generation)?$/i.test(model)
  ) return 'legacy'
  if (/^PRO (?:500|1000|2000|3000|4000|4500|5000|6000) Blackwell(?: Generation)?$/i.test(model)) return 'blackwell'
  return null
}
