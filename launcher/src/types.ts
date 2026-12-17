export type Values = Record<string, string>
export type Language =
  | 'auto'
  | 'ar'
  | 'en'
  | 'zh-CN'
  | 'zh-TW'
  | 'es'
  | 'pt-BR'
  | 'fr'
  | 'de'
  | 'ru'
  | 'it'
  | 'pl'
  | 'tr'
  | 'ko'
/** The sidebar's pages. */
export type Tab = 'Play' | 'Graphics' | 'Controls' | 'Game' | 'Fix' | 'More'
/** The tabs of the More page. */
export type MoreTab = 'launcher' | 'advanced' | 'log'
export type ProcessKind = 'play' | 'shaders' | 'profile'
export type SprintMode = 'click' | 'hold' | 'tap' | 'holda'
export type PromptStyle = 'auto' | 'keys' | 'xbox' | 'playstation'
export type AutoCenterMode = 'auto' | 'off' | 'on'
export type LogFilter = 'all' | 'game' | 'shaders'
export type PresetId = 'beer' | 'ember' | 'obsidian' | 'paper' | 'zinc' | 'chalk' | 'ink'
export type BackendPresetId = 'beer' | 'ember' | 'obsidian' | 'paper' | 'zinc' | 'chalk'

export interface Paths {
  gameDir: string
  beerExe: string
  dataDir: string
  cacheDir: string
  bindings: string
  shaderReplace: string
}

export interface LaunchOptions {
  console: string
  resolution: string
  skipIntro: boolean
  streamBudget: number | null
  cardBudget: number | null
  keptMipsMb: number | null
  ultimateEdition: boolean
  bonusPack: boolean
  fastShaderMath: boolean
  consoleParity: boolean
  consoleRtDefaults: boolean
  steadyGi: boolean
  dlssPreset: string
  dlssInt8: string
  rt: string
  mipBias: number | null
  subrenderWorkers: number
  lazyPipelines: boolean
  perfOverlay: boolean
  hidePipelineBanner: boolean
  recordMetrics: boolean
  autoMinimize: boolean
  cleanCache: boolean
  gameLanguage: string
  ultrawide: boolean
  allowTearing: boolean
  vsync: boolean
  asyncCompute: boolean
  /** 'game' (the game's own), 'fix' or 'varied'. */
  weather: string
  /** How much Varied weather changes: 'low', 'medium', 'high' or 'extreme'. */
  weatherVariance: string
  /** The FPS counter's corner: 'top-left', 'top-right', 'bottom-left' or 'bottom-right'. */
  perfCorner: string
  /** Frame pacing: 'cap' (the default: the FPS cap holds), 'smooth' or 'off' (no FPS cap). */
  framePacing: string
  /** The shown FPS cap: 'off' (the default), 'auto' or pictures shown a second, frame generation's included. */
  frameCapShown: string
  /** TrueKeys, the native keyboard and mouse mod. */
  trueKeys: boolean
  /** The optional trainer menu (off by default). */
  trainer: boolean
  /** The trainer's menu key and module list key: a key name such as 'U', or 'Pad Y'. */
  trainerMenuKey: string
  trainerListKey: string
  dsTriggers: boolean
  dsTriggerStrength: string
  dsLightbar: string
  dsHaptics: boolean
  dstorageCacheGb: number | null
  useMfgUnlocker: boolean
  mfgUnlocker: string
  preloadThreads: string
  input: string
  /** The display to play on (`\\.\DISPLAY2`); empty: the primary. */
  display: string
  /** The base frames a second the onboarding set up for: 30, 40 or 60. */
  targetFps: number
}

export interface Theme {
  preset: string
  colors: Values
}

/** How the Linux launcher runs beer.exe (empty fields: found automatically). */
export interface LinuxRunner {
  /** `wine`, or Proton (empty). */
  runner: string
  proton: string
  wine: string
  prefix: string
}

export interface Config {
  paths: Paths
  launch: LaunchOptions
  theme: Theme
  language: Language
  /** Which of the launcher's default changes the config has had (kept as read). */
  defaultsRevision?: number
  /** Linux only. */
  linux?: LinuxRunner
  /** The onboarding revision this config has been through (0: not yet). */
  onboarded?: number
  /** The shader translator the shader cache was last accepted for, and its version. */
  shaderTranslator?: string
  shaderTranslatorVersion?: string
}

export interface Definition {
  key: string
  label: string
  description: string
  choices: string[]
  defaultDetail: string | null
  advanced: boolean
  launchOnly: boolean
}

export interface Bootstrap {
  appVersion: string
  /** `windows` or `linux`. */
  platform?: string
  systemLanguage: string | null
  config: Config
  configPath: string
  defaultLaunch: LaunchOptions
  /** Beer's starting settings.ini values: what Reset returns a setting to. */
  startingValues: Values
  definitions: Definition[]
  notice: string | null
  /** The onboarding revision a config must have been through. */
  onboardingRevision: number
  /** This version's shader translator: a new one means a new shader cache. */
  shaderTranslator: string
}

export interface UpdateInfo {
  currentVersion: string
  latestVersion: string
  updateAvailable: boolean
  releaseName: string
  releaseUrl: string
  notes: string
  assetUrl: string | null
  assetSize: number | null
  checksumsUrl: string | null
  source?: string
}

export interface UpdateProgress {
  stage: string
  message: string
  bytes: number
  total: number | null
}

export interface Hardware {
  gpu: string | null
  vramBytes: number | null
  logicalCores: number
  ramBytes: number | null
  monitor: [number, number] | null
  os: string
}

/** The Recommended setup for this PC (`recommend.rs`). */
export interface Recommendation {
  basis: string
  knownCard: boolean
  /** What on this PC is not tested yet ("Radeon graphics", "Intel hybrid processor", ...). */
  experimental: string[]
  console: string
  resolution: string
  preloadThreads: string
  dlssPreset: string
  subrenderWorkers: number
  /** The texture cache in MB for the card's memory; null leaves the engine's own size. */
  keptMipsMb: number | null
  tier: number
  /** The estimated base frames a second with these settings. */
  baseFps: number
  settings: Values
}

/** The player's onboarding choices (`recommend.rs` `Choices`). */
export interface RecommendChoices {
  resolution?: string
  monitor?: [number, number]
  targetFps?: number
  frameGeneration?: boolean
  console?: string
}

/** One value's estimated effect (`recommend.rs` `Effect`). */
export interface Effect {
  key: string
  value: string
  fpsPercent: number
  vramMb: number
}

/** A display attached to the desktop (`setup_probe.rs`). */
export interface Display {
  device: string
  name: string
  width: number
  height: number
  hz: number
  primary: boolean
}

export type DriveKind = 'nvme' | 'ssd' | 'hdd' | 'unknown'

export interface ProcessStatus {
  kind: ProcessKind
  active: boolean
  message: string
  done: number | null
  total: number | null
  failed: boolean
}

export interface LogLine {
  source: string
  text: string
}

export interface StoredLogLine extends LogLine {
  category: 'game' | 'shaders'
  timestamp: string
}

export interface Package {
  id: string
  title: string
  detail: string
  folder: string
  status: 'Verified' | 'Installed' | 'Missing'
  missing: string[]
  mismatched: string[]
}

export interface RuntimeProgress {
  id: string
  message: string
  bytes: number
  total: number | null
}

export interface PathCheckState {
  state: 'ok' | 'missing' | 'optional' | 'error'
  detail: string
}

export interface ShaderStats {
  translated: number | null
  total: number | null
  cached: number | null
  pipelines: number | null
}

export interface LiveTelemetry {
  startedAt: number | null
  fps: number | null
  frameMs: number | null
}

export interface Bindings {
  /** bindings.ini `Enabled`; false when the user turned Beer's mouse & keyboard off (e.g. for another input tool). Not editable in the UI, only round-tripped. */
  enabled: boolean
  sensitivity: number
  nativeAim: boolean
  aimSensitivity: number
  invertY: boolean
  menuMouse: boolean
  prompts: PromptStyle
  keyboardDriving: boolean
  vehicleAutoCenter: AutoCenterMode
  nativeActions: boolean
  wheelWeaponSwitch: boolean
  wheelZoom: boolean
  sprintMode: SprintMode
  /** `smart` (keys by where the player is, for the game's Classic scheme) or `simple` (one pad button per key). */
  keyStyle: 'smart' | 'simple'
  keys: Record<string, string[]>
}

export interface BindingsPayload {
  /** The file loaded, and its SHA-256 (null when it does not exist yet). */
  source: { path: string; digest: string | null }
  /** Null when the file does not read as bindings; see `error`. */
  bindings: Bindings | null
  error: string | null
}

export interface SetupCheck {
  id: string
  title: string
  status: 'ok' | 'warn' | 'bad' | 'info'
  detail: string
  fix?: string | null
  admin: boolean
  reboot: boolean
}

export interface SaveSource {
  dataDir: string
  label: string
  /** Found through the folder the user picked. */
  chosen: boolean
  slots: number
  newest: number
}
