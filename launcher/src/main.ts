import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { confirm, message, open, save } from '@tauri-apps/plugin-dialog'
import {
  allowsNative,
  renderDimensions,
  advancedGroup,
  advancedGroups,
  autoCenterOptions,
  bindingDefaults,
  customRows,
  defaultKeys,
  friendlyDescriptions,
  icons,
  isBinarySwitchDef,
  keybindGroups,
  moreTabs,
  oneKeyActions,
  everywhereActions,
  launchFields,
  neuralRenderingCard,
  pages,
  pathFields,
  promptStyleOptions,
  keyStyleOptions,
  smartOnlyBindings,
  rowLabels,
  rowWords,
  runtimeHighlights,
  sectionOf,
  sections,
  segmentedTitleControls,
  sprintModeOptions,
  inputChoices,
  type LaunchFieldMeta,
  type SectionMeta,
  type SegmentedOption,
} from './controls'
import { getLanguage, LAUNCHER_LANGUAGES, setLanguage, t } from './i18n'
import {
  applyThemeToDocument,
  buildThemeForPreset,
  contrastInkForHex,
  CORE_TOKEN_KEYS,
  detectActivePreset,
  formatCssTokensSnippet,
  getPreset,
  hasCustomTokenOverrides,
  isValidHex,
  normalizeHex,
  PALETTE_PRESETS,
  resolveEffectiveTokens,
  THEME_TOKENS,
} from './palette'
import type {
  AutoCenterMode,
  Bindings,
  BindingsPayload,
  Bootstrap,
  Config,
  Definition,
  Hardware,
  LaunchOptions,
  LiveTelemetry,
  LogFilter,
  LogLine,
  Package,
  PathCheckState,
  LinuxRunner,
  Paths,
  PresetId,
  ProcessKind,
  ProcessStatus,
  PromptStyle,
  RuntimeProgress,
  SaveSource,
  SetupCheck,
  MoreTab,
  ShaderStats,
  SprintMode,
  StoredLogLine,
  Tab,
  UpdateInfo,
  UpdateProgress,
  Values,
  Recommendation,
  RecommendChoices,
  Effect,
  Display,
  DriveKind,
} from './types'
import { backendText } from './backend-text'
import { watchSegmented } from './fit'
import './theme.css'
import './style.css'
import './shell.css'

const PAGE_ICONS: Record<Tab, string> = {
  Play: icons.home,
  Graphics: icons.monitor,
  Controls: icons.gamepad,
  Game: icons.mug,
  Fix: icons.setup,
  More: icons.settings,
}
const TABS = pages.map(page => ({ ...page, icon: PAGE_ICONS[page.id] }))
const LABEL_OVERRIDES = new Map(rowLabels.map(row => [row.key, row.label]))
const CUSTOM_ROWS = new Map(customRows.map(row => [row.key, row]))

const TITLE_CASE: Values = {
  default: 'Auto',
  borderless: 'Borderless',
  windowed: 'Windowed',
  dlss: 'DLSS',
  fsr: 'FSR',
  xess: 'XeSS',
  rcas: 'RCAS',
  cas: 'CAS',
  off: 'Off',
  on: 'On',
  boost: 'Boost',
  hardware: 'Hardware',
  native: 'Native / DLAA',
  quality: 'Quality',
  balanced: 'Balanced',
  performance: 'Performance',
  'ultra quality': 'Ultra Quality',
  'ultra performance': 'Ultra Performance',
  '2x': '2×',
  '3x': '3×',
  '4x': '4×',
  low: 'Low',
  medium: 'Medium',
  high: 'High',
  ultra: 'Ultra',
  full: 'Full',
  game: 'Game curve',
  renodrt: 'RenoDRT',
  aces: 'ACES',
  dice: 'DICE',
  reinhard: 'Reinhard',
  renodx: 'RenoDX',
  psychov: 'PsychoV-22',
}

const MAX_LOG_LINES = 8000
const app = document.querySelector<HTMLDivElement>('#app')!

/* Application State */
let boot: Bootstrap
let config: Config
let tab: Tab = 'Play'
let hardware: Hardware | undefined
let values: Values = {}
let definitions = new Map<string, Definition>()
let process: ProcessStatus | undefined
let starting = false
let stopping = false
let runtimeBusy = false
let runtimeLoading = false
let runtimeProgress: RuntimeProgress | undefined
let updateInfo: UpdateInfo | undefined
let updateChecking = false
let updateInstalling = false
let updateProgress: UpdateProgress | undefined
let updateDismissed = false
let packages: Package[] = []
let runtimesChecked = false
let runtimeRequest = 0
let settingsRequest = 0
let configQueue: Promise<void> = Promise.resolve()
let settingsQueue: Promise<void> = Promise.resolve()
let pendingSettingWrites: Values = {}
let settingFlushTimer: number | undefined
let savingCount = 0
let saveFlashText = ''
let saveFlashTimer: number | undefined
let ready = false
let pathStates: Record<keyof Paths, PathCheckState> = {
  gameDir: { state: 'missing', detail: 'Checking…' },
  beerExe: { state: 'missing', detail: 'Checking…' },
  dataDir: { state: 'missing', detail: 'Checking…' },
  cacheDir: { state: 'missing', detail: 'Checking…' },
  bindings: { state: 'optional', detail: 'Optional' },
  shaderReplace: { state: 'optional', detail: 'Auto' },
}
type NoticeAction = { label: string; action: string; primary?: boolean }
let notice: { text: string; error: boolean; actions?: NoticeAction[] } | undefined
let logLines: StoredLogLine[] = []
let logFilter: LogFilter = 'all'
let autoScroll = true
let moreTab: MoreTab = 'launcher'
let rawOpen = false
/** The collapsible groups (key bindings) the player opened. */
const openGroups = new Set<string>()
/** The search box: its text, its results and the one picked with the arrow keys. */
let finder: { query: string; hits: SearchHit[]; active: number } = { query: '', hits: [], active: 0 }
let paletteOpen = false
let tokensOpen = false
let colorSaveTimer: number | undefined
let copyFeedbackTimer: number | undefined
let bindingsState: Bindings | undefined
/** The file the Controls tab loaded and its revision; saves must match it. */
let bindingsSource: BindingsPayload['source'] | undefined
let bindingsLoading = false
/** Saves and resets run one at a time, in order; stale replies are dropped. */
let bindingsQueue: Promise<void> = Promise.resolve()
let bindingsRevision = 0
let bindingsError: string | undefined
let bindingsSaveTimer: number | undefined
let capturingBind: { action: string; index: number | null } | null = null
type TexpackStatus = { state: 'ok' | 'missing' | 'wrong'; path: string }
let texpackStatus: TexpackStatus | undefined
let texpackBusy = false
/** The NVIDIA shader heap check: undefined until checked, null where it does not apply. */
let nvheap: SetupCheck | null | undefined
let nvheapBusy = false
/** TrueKeys in the game folder: undefined until checked. */
let truekeysState: 'missing' | 'installed' | 'broken' | undefined
let truekeysBusy: 'install' | 'uninstall' | null = null
/** Play's error while TrueKeys is on but not in place (truekeys.rs NOT_INSTALLED). */
const TRUEKEYS_NOT_INSTALLED = 'TrueKeys is on but not installed in the game folder. Reinstall it, or turn it off.'

let telemetry: LiveTelemetry = { startedAt: null, fps: null, frameMs: null }
let shaderStats: ShaderStats = { translated: null, total: null, cached: null, pipelines: null }
let shaderPipelineSum = 0

/* ============================================================================
 * Utilities
 * ============================================================================ */

function el<T extends HTMLElement = HTMLElement>(id: string): T | null {
  return document.getElementById(id) as T | null
}

function esc(value: unknown): string {
  return String(value ?? '').replace(/[&<>"']/g, ch => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  })[ch]!)
}

function tx(source: string, ...args: (string | number)[]): string {
  return esc(t(source, ...args))
}

function baseName(path: string): string {
  const clean = path.replace(/[\\/]+$/, '')
  return clean.split(/[\\/]/).pop() || clean
}

function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return t('{0} GiB', (bytes / 1024 ** 3).toFixed(1).replace(/\.0$/, ''))
  if (bytes >= 1024 ** 2) return t('{0} MiB', (bytes / 1024 ** 2).toFixed(1).replace(/\.0$/, ''))
  if (bytes >= 1024) return t('{0} KiB', Math.round(bytes / 1024))
  return t('{0} B', bytes)
}

function formatDuration(ms: number): string {
  const totalSec = Math.max(0, Math.floor(ms / 1000))
  const hours = Math.floor(totalSec / 3600)
  const mins = Math.floor((totalSec % 3600) / 60)
  const secs = totalSec % 60
  const pad = (n: number) => String(n).padStart(2, '0')
  return hours > 0 ? `${pad(hours)}:${pad(mins)}:${pad(secs)}` : `${pad(mins)}:${pad(secs)}`
}

function formatTimestamp(): string {
  const d = new Date()
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`
}

function compactGpuName(gpu: string | null | undefined): string {
  if (!gpu) return hardware ? t('No GPU reported') : t('Detecting…')
  return gpu
    .replace(/\bNVIDIA\s+GeForce\s+/i, '')
    .replace(/\bAMD\s+Radeon\s+/i, 'Radeon ')
    .replace(/\bIntel\(R\)\s+/i, 'Intel ')
    .replace(/\(TM\)|\(R\)/g, '')
    .replace(/\s+/g, ' ')
    .trim()
}

function isNvidiaGpu(): boolean {
  return !hardware?.gpu || /nvidia|geforce|rtx|gtx/i.test(hardware.gpu)
}

function isIntelGpu(): boolean {
  return Boolean(hardware?.gpu && /\bintel\b|\barc\b/i.test(hardware.gpu))
}

/** The card's RTX series (20, 30, 40, 50…), or 0 when its name does not say. */
function rtxSeries(): number {
  const m = hardware?.gpu?.match(/\bRTX\s*(\d{2})\d{2}\b/i)
  return m ? Number(m[1]) : 0
}

/**
 * The runtimes this PC and the current settings load. Direct3D 12 and SDL
 * always; DLSS, Ray Reconstruction, Neural Rendering's model (NVIDIA's
 * signed one on RTX 50 and RTX PRO Blackwell, the hash-pinned openNR build on
 * RTX 20/30/40, RTX A and RTX Ada, only
 * when it is turned on), Frame Warp's runtime (only when it is turned on)
 * and Streamline by setting; the INT8
 * accelerator on RTX 20/30; the frame gen unlock where the card lacks DLSS
 * frame generation (RTX 20/30, or 3×/4× on RTX 40); FSR and XeSS only when
 * chosen. The others are optional.
 */
function neededRuntimeIds(): Set<string> {
  const ids = new Set(['agility', 'sdl'])
  const nvidia = isNvidiaGpu()
  const series = rtxSeries()
  const up = settingValue('upscaler')
  const fg = settingValue('frame_generation')
  const fgOn = fg !== 'default' && fg !== 'off'
  const gen = settingValue('frame_generator')
  const dlss = nvidia && up !== 'off' && up !== 'fsr' && up !== 'xess'
  const dlssFg = nvidia && fgOn && gen !== 'fsr' && gen !== 'xess'
  if (dlss) ids.add('dlss')
  if (dlss && settingValue('ray_reconstruction') === 'on') ids.add('dlss-rr')
  if (nvidia && settingValue('neural_rendering') === 'on') {
    // GeForce RTX and the workstation RTX cards (RTX A, Ada, PRO Blackwell).
    const nr = hardware?.gpu ? neuralRenderingCard(hardware.gpu) : null
    if (nr === 'blackwell') ids.add('dlss-nr')
    else if (nr === 'legacy') ids.add('dlss-nr-compat')
  }
  if (nvidia && settingValue('frame_warp') === 'on') ids.add('dlss-latewarp')
  if (dlss && (series === 20 || series === 30) && config.launch.dlssInt8 !== 'off') ids.add('dlss-int8')
  if (dlssFg || (nvidia && settingValue('reflex') === 'on')) ids.add('streamline')
  if (dlssFg && (series === 20 || series === 30 || (series === 40 && fg !== '2x'))) ids.add('mfg')
  if (up === 'fsr' || (fgOn && gen === 'fsr') || (!nvidia && up !== 'off' && up !== 'xess')) ids.add('fsr')
  if (up === 'xess' || (fgOn && gen === 'xess')) ids.add('xess')
  return ids
}

function neededPackages(): Package[] {
  const ids = neededRuntimeIds()
  return packages.filter(p => ids.has(p.id))
}

function neededMissingIds(): string[] {
  return neededPackages()
    .filter(p => p.status !== 'Verified')
    .map(p => p.id)
}

function frameGenerationOptions(): SegmentedOption[] {
  const gen = settingValue('frame_generator')
  const xessNonIntel = gen === 'xess' && !isIntelGpu()
  const fsrOnly2x = gen === 'fsr'
  if (!xessNonIntel && !fsrOnly2x) return segmentedTitleControls.frame_generation
  const reason = fsrOnly2x
    ? 'FSR Frame Generation supports 2× only.'
    : 'Intel XeSS Frame Generation runs at 2× on NVIDIA/AMD GPUs (3×/4× require Intel Arc).'
  return segmentedTitleControls.frame_generation.map(opt =>
    opt.value === '3x' || opt.value === '4x' ? { ...opt, disabled: true, title: reason } : opt,
  )
}

function beerRootDir(): string {
  return config.paths.beerExe.replace(/[\\/][^\\/]+$/, '')
}

function isBusyProcess(): boolean {
  return starting || !!process?.active
}

function settingValue(key: string): string {
  return pendingSettingWrites[key] ?? values[key] ?? 'default'
}

/** A setting's Beer default: its starting value (the tested setup), else the title's own. */
function beerDefault(key: string): string {
  return boot.startingValues?.[key] ?? 'default'
}

function isTitleModified(key: string): boolean {
  return settingValue(key) !== beerDefault(key)
}

function isLaunchModified(key: keyof LaunchOptions): boolean {
  // The input is chosen once at the start and has no default to go back to:
  // blank would leave Play disabled.
  if (key === 'input') return false
  return config.launch[key] !== boot.defaultLaunch[key]
}

function isFieldModified(key: string): boolean {
  if (key === 'resolution') return config.launch.resolution !== boot.defaultLaunch.resolution
  const def = definitions.get(key)
  if (def && !def.launchOnly) return isTitleModified(key)
  return isLaunchModified(key as keyof LaunchOptions)
}

function dlssFgStackState(): {
  checked: boolean
  dlssReady: boolean
  streamlineReady: boolean
  mfgReady: boolean
  missingIds: string[]
} {
  if (!runtimesChecked || packages.length === 0) {
    return { checked: false, dlssReady: false, streamlineReady: false, mfgReady: false, missingIds: [] }
  }
  const ok = (id: string) => {
    const p = packages.find(pkg => pkg.id === id)
    return !!p && p.status !== 'Missing'
  }
  const dlssReady = ok('dlss')
  const streamlineReady = ok('streamline')
  const mfgReady = ok('mfg')
  const missingIds: string[] = []
  if (!dlssReady) missingIds.push('dlss')
  if (!streamlineReady) missingIds.push('streamline')
  if (!mfgReady) missingIds.push('mfg')
  return { checked: true, dlssReady, streamlineReady, mfgReady, missingIds }
}

/**
 * Frame pacing Off or Smooth (`BEER_FRAME_PACING`) puts the game's FPS cap
 * at 300, so the FPS cap row does nothing then. Console parity keeps the cap.
 */
function fpsCapLifted(): boolean {
  const pacing = config.launch.framePacing
  return (pacing === 'off' || pacing === 'smooth') && !config.launch.consoleParity
}

/** Contextual dimming rules (`when` + `offHint`). */
function getFieldDimState(key: string): { disabled: boolean; offHint?: string } {
  if (key === 'frame_rate' && fpsCapLifted()) {
    return { disabled: true, offHint: t('Frame pacing Off and Smooth remove this cap.') }
  }
  const up = settingValue('upscaler')
  const fg = settingValue('frame_generation')
  const fgOff = fg === 'default' || fg === 'off'
  const gen = settingValue('frame_generator')

  if (key === 'upscaler_mode' || key === 'upscaler_sharpening') {
    if (up === 'off') return { disabled: true, offHint: t('Choose DLSS, FSR or XeSS to adjust this.') }
  }
  if (key === 'reflex' && hardware?.gpu && !isNvidiaGpu()) {
    return { disabled: true, offHint: t('NVIDIA cards only.') }
  }
  if (key === 'dlssPreset' || key === 'ray_reconstruction' || key === 'dlssInt8') {
    if (up === 'off' || up === 'fsr' || up === 'xess') {
      return { disabled: true, offHint: t('Only when Upscaler is set to DLSS or Auto.') }
    }
  }
  if (key === 'neural_rendering' || key === 'neural_rendering_scale') {
    // A setting left on can always be turned off. The game itself checks the
    // card, the model's signature or hash and the driver before it runs.
    const on = settingValue('neural_rendering') === 'on'
    if (key === 'neural_rendering' && on) return { disabled: false }
    if (!isNvidiaGpu() || (hardware?.gpu && !neuralRenderingCard(hardware.gpu))) {
      return { disabled: true, offHint: t('Needs an RTX 20 to 50 series card or a workstation RTX card.') }
    }
    if (up === 'off') return { disabled: true, offHint: t('Choose DLSS, FSR or XeSS to adjust this.') }
    if (key === 'neural_rendering_scale' && !on) {
      return { disabled: true, offHint: t('Only when Neural Rendering is on.') }
    }
  }
  if (key === 'frame_warp' || key === 'frame_warp_reach') {
    // A switch left on can always be turned off. The game itself checks the
    // card, the runtime's signature and the frame generator before it warps.
    const on = settingValue('frame_warp') === 'on'
    if (key === 'frame_warp' && on) return { disabled: false }
    if (!isNvidiaGpu() || (hardware?.gpu && !/\bRTX\b/i.test(hardware.gpu))) {
      return { disabled: true, offHint: t('Needs an NVIDIA RTX card.') }
    }
    if (up === 'off') return { disabled: true, offHint: t('Choose DLSS, FSR or XeSS to adjust this.') }
    // Auto picks DLSS frame generation on NVIDIA cards.
    if (!fgOff && gen !== 'dlss' && gen !== 'default') {
      return { disabled: true, offHint: t('Frame Warp works with DLSS frame generation only.') }
    }
    if (key === 'frame_warp_reach' && !on) return { disabled: true, offHint: t('Only when Frame Warp is on.') }
  }
  if (key === 'upscaler_sharpener') {
    if (up === 'off' || up === 'fsr' || up === 'xess') {
      return { disabled: true, offHint: t('Only when Upscaler is set to DLSS or Auto (FSR/XeSS handle sharpening).') }
    }
    const sharp = settingValue('upscaler_sharpening')
    if (sharp === 'off') {
      return { disabled: true, offHint: t('Only when Upscaler Sharpening is on.') }
    }
  }
  if (key === 'frame_generator') {
    if (fgOff) return { disabled: true, offHint: t('Turn on Frame Generation above to choose DLSS, FSR, or XeSS.') }
  }
  if (key === 'useMfgUnlocker') {
    if (fgOff) return { disabled: true, offHint: t('Turn on Frame Generation above to use the frame gen unlock.') }
    if (gen === 'fsr' || gen === 'xess') return { disabled: true, offHint: t('Only used with DLSS Frame Generation.') }
  }
  return { disabled: false }
}

/* ============================================================================
 * Notices & Instant Auto-Save Persistence
 * ============================================================================ */

function setNotice(text?: unknown, error = false, actions?: NoticeAction[]): void {
  notice = text === undefined || text === '' ? undefined : { text: String(text), error, actions }
  renderNotice()
}

function refineFailureNotice(raw: string): { text: string; actions: NoticeAction[] } {
  // Refine the backend's diagnosis, never a code embedded in a panic or quoted game output.
  // In particular, 0xC0000409 alone says nothing about VRAM (#216).
  const isPagefileOom = /^Windows ran out of virtual memory \/ pagefile/i.test(raw)
  const gpuCode = /^GPU (?:failure|Driver Reset \/ Device Removed) \(0x(887a000[567])\)/i.exec(raw)?.[1]
  const isVramOom = /^Out of VRAM\b/i.test(raw)
  if (/internal Beer error|0xc0000409/i.test(raw) && !isVramOom) {
    return { text: raw, actions: [{ label: 'Open Logs Folder', action: 'open-logs' }] }
  }
  const missingFixes = setupChecks.filter(isBulkSetupFix)
  const warnings = setupChecks.filter(c => (c.status === 'bad' || c.status === 'warn') && !c.fix)

  const actions: NoticeAction[] = []
  if (missingFixes.length > 0) {
    actions.push({ label: t('Apply missing fixes ({0})', missingFixes.length), action: 'setup-apply-all', primary: true })
    actions.push({ label: t('Open PC Setup'), action: 'notice-open-setup' })
  }

  if (isPagefileOom) {
    const pf = setupChecks.find(c => c.id === 'pagefile')
    if (pf?.fix) {
      return {
        text: t('Windows ran out of virtual memory (os error 1455). {0} Click below to set your pagefile to System Managed, then restart Windows.', backendText(pf.detail)),
        actions: [
          { label: 'Set Pagefile to System Managed', action: 'setup-pagefile', primary: true },
          { label: 'Open PC Setup', action: 'notice-open-setup' },
          { label: 'Open Logs Folder', action: 'open-logs' },
        ],
      }
    }
    const detail = pf?.status === 'warn'
      ? backendText(pf.detail)
      : t('Free up 20+ GB on your Windows drive (or add a pagefile on another SSD) and close browsers/heavy apps.')
    return {
      text: t('Windows ran out of virtual memory (os error 1455). Commit limit was exhausted. {0}', detail),
      actions: [
        { label: 'Open PC Setup', action: 'notice-open-setup' },
        { label: 'Open Logs Folder', action: 'open-logs' },
      ],
    }
  }

  if (gpuCode || isVramOom) {
    // Play's diagnosis can name the device's own reason: a hang or a reset.
    const reason = /^GPU failure \(0x887A0005\)\. (DXGI_ERROR_DEVICE_(?:HUNG \(0x887A0006\)|RESET \(0x887A0007\)))\.$/.exec(raw)?.[1]
    const prefix = gpuCode
      ? t('GPU failure (0x{0})', gpuCode.toUpperCase()) + (reason ? ' · ' + reason : '')
      : t('Out of video memory')

    if (missingFixes.length > 0) {
      const names = missingFixes.map(c => t(c.title)).join(', ')
      return {
        text: t('{0}. Review these items in PC Setup and try again: {1}.', prefix, names),
        actions: [...actions, { label: t('Open Logs Folder'), action: 'open-logs' }],
      }
    }

    // All PC Setup fixes are already applied — only suggest settings not yet lowered.
    const tips: string[] = []
    const tex = String(settingValue('texture_detail') ?? 'default').toLowerCase()
    if (tex === 'default' || tex === 'full' || tex === '0') tips.push(t('lower Texture Detail (-1 or -2)'))
    const fg = String(settingValue('frame_generation') ?? 'off').toLowerCase()
    if (fg !== 'off' && fg !== 'default' && fg !== '0') tips.push(t('try Frame Generation Off'))
    const mode = String(settingValue('upscaler_mode') ?? '').toLowerCase()
    if (mode === 'native' || mode === 'ultra quality' || mode === 'quality') {
      tips.push(t('lower Upscaler Mode to Balanced or Performance'))
    }
    if (config.launch.console === 'series-x') {
      tips.push(t('try Series S profile to cut VRAM usage'))
    }
    if (warnings.length > 0) {
      tips.push(t('check {0} in PC Setup', warnings.map(w => t(w.title)).join(', ')))
    }
    tips.push(t('close browsers and overlays (Discord, GeForce Experience, RivaTuner)'))

    const nextStep = tips.length > 0 ? t('To reduce GPU memory pressure: {0}.', tips.join('; ')) : ''
    return {
      text: t('{0}. {1} If this continues, share your logs.', prefix, nextStep),
      actions: [
        { label: t('Open Graphics Settings'), action: 'notice-open-graphics', primary: true },
        { label: t('Open Logs Folder'), action: 'open-logs' },
      ],
    }
  }

  actions.push({ label: t('Open Logs Folder'), action: 'open-logs' })
  return { text: raw, actions }
}

function renderNotice(): void {
  // During the onboarding: its own line, over the launcher's.
  const onboard = el('onboard-notice')
  if (onboard) {
    onboard.hidden = !notice
    onboard.classList.toggle('error', !!notice?.error)
    onboard.textContent = notice ? backendText(notice.text) : ''
  }
  const host = el('notice')
  if (!host) return
  if (!notice) {
    host.hidden = true
    return
  }
  host.hidden = false
  host.classList.toggle('error', notice.error)
  const actionsHtml = notice.actions?.length
    ? `<div class="notice-actions">${notice.actions
        .map(a => `<button type="button" class="btn sm${a.primary ? ' primary' : ''}" data-action="${esc(a.action)}"><span>${tx(a.label)}</span></button>`)
        .join('')}</div>`
    : ''
  host.innerHTML = `<div class="notice-body"><span>${esc(backendText(notice.text))}</span>${actionsHtml}</div>
    <button type="button" class="notice-close" data-action="dismiss-notice" aria-label="${tx('Dismiss notice')}">${icons.close}</button>`
}

function flashSaved(label: string): void {
  saveFlashText = label
  window.clearTimeout(saveFlashTimer)
  updateSyncPill()
  saveFlashTimer = window.setTimeout(() => {
    saveFlashText = ''
    updateSyncPill()
  }, 2400)
}

function updateSyncPill(): void {
  const pill = el('settings-sync-pill')
  if (!pill) return
  if (savingCount > 0) {
    pill.classList.add('is-busy')
    pill.innerHTML = `<span class="dot live"></span><span>${tx('Saving…')}</span>`
  } else if (saveFlashText) {
    pill.classList.remove('is-busy')
    pill.innerHTML = `<span class="dot ok"></span><span>${esc(saveFlashText)}</span>`
  } else {
    pill.classList.remove('is-busy')
    pill.innerHTML = `<span class="dot ok"></span><span>${tx('Auto-saved')}</span>`
  }
  pill.classList.toggle('is-flash', savingCount === 0 && !!saveFlashText)
  pill.title = t('Changes save automatically')
}

function saveConfig(flashLabel?: string): Promise<void> {
  const snapshot = structuredClone(config)
  savingCount++
  updateSyncPill()
  const write = configQueue.then(() => invoke<void>('save_config', { config: snapshot }))
  configQueue = write
    .then(() => {
      if (flashLabel) flashSaved(t('Saved · {0}', t(flashLabel)))
    })
    .catch(error => setNotice(error, true))
    .finally(() => {
      savingCount = Math.max(0, savingCount - 1)
      updateSyncPill()
    })
  return write
}

function flushSettingWrites(flashLabel?: string): Promise<void> {
  window.clearTimeout(settingFlushTimer)
  settingFlushTimer = undefined
  const batch = { ...pendingSettingWrites }
  const keys = Object.keys(batch)
  if (!keys.length) return settingsQueue
  pendingSettingWrites = {}

  if (!config.paths.dataDir) {
    setNotice(t('Configure Data Directory in Settings → Game & Paths to save settings.ini.'), true)
    return Promise.resolve()
  }

  savingCount++
  settingsRequest++
  updateSyncPill()
  const dataDir = config.paths.dataDir
  const write = settingsQueue.then(() => invoke<Values>('save_settings', { dataDir, changes: batch }))
  let failed = false
  settingsQueue = write
    .then(result => {
      values = result
      if (flashLabel) flashSaved(t('Saved · {0}', t(flashLabel)))
    })
    .catch(error => {
      failed = true
      setNotice(error, true)
    })
    .finally(() => {
      savingCount = Math.max(0, savingCount - 1)
      updateSyncPill()
      if (failed) void refreshSettings()
    })
  return settingsQueue
}

/** Shown before DLSS 5 is turned on: it works the card hard, and F9 shows its heat and power. */
const NEURAL_RENDERING_WARNING = 'DLSS 5 is experimental and keeps your graphics card at full load the whole time you play. That can wear a card faster, and a card that already runs hot or is poorly cooled can be damaged. While DLSS 5 is on, press F9 in the game: it shows your GPU temperature, GPU power against its limit, and CPU temperature. Keep the GPU under 83 °C. If it stays at 83 °C or more (shown in red), or the power sits at its limit with the fans at full speed, turn DLSS 5 off. You turn it on at your own risk.'

function saveTitleSetting(key: string, nextValue: string, label?: string, debounceMs = 0): void {
  if (key === 'neural_rendering' && nextValue === 'on' && settingValue('neural_rendering') !== 'on') {
    void confirm(t(NEURAL_RENDERING_WARNING), {
      title: t('DLSS 5 works your graphics card hard'),
      kind: 'warning',
      okLabel: t('Turn on'),
      cancelLabel: t('Cancel'),
    })
      .catch(() => false)
      .then((ok) => {
        if (ok) applyTitleSetting(key, nextValue, label, debounceMs)
        else refreshSettingsViewPreservingFocus()
      })
    return
  }
  applyTitleSetting(key, nextValue, label, debounceMs)
}

function applyTitleSetting(key: string, nextValue: string, label?: string, debounceMs = 0): void {
  if (nextValue === 'default') delete values[key]
  else values[key] = nextValue
  pendingSettingWrites[key] = nextValue

  // Clamp 3x/4x down to 2x when switching to a generator that caps this GPU at 2x.
  if (key === 'frame_generator' && (nextValue === 'fsr' || (nextValue === 'xess' && !isIntelGpu()))) {
    const fg = settingValue('frame_generation')
    if (fg === '3x' || fg === '4x') {
      values.frame_generation = '2x'
      pendingSettingWrites.frame_generation = '2x'
    }
  }

  const readable = label ?? definitions.get(key)?.label ?? key
  const valLabel = key === 'upscaler' && nextValue === 'off' ? t('Game Default (TAAU)')
    : nextValue === 'default' ? t('Auto') : formatChoiceLabel(nextValue)
  const flashMsg = `${t(readable)}: ${t(valLabel)}`

  if (debounceMs > 0) {
    window.clearTimeout(settingFlushTimer)
    settingFlushTimer = window.setTimeout(() => {
      void flushSettingWrites(flashMsg)
    }, debounceMs)
  } else {
    void flushSettingWrites(flashMsg)
  }
}

function scheduleColorSave(): void {
  window.clearTimeout(colorSaveTimer)
  colorSaveTimer = window.setTimeout(() => {
    void saveConfig().catch(() => undefined)
  }, 220)
}

/* ============================================================================
 * Live Process Log Parsing (FPS & Shader Prep Counters)
 * ============================================================================ */

function resetLiveMetrics(kind: ProcessKind): void {
  telemetry = { startedAt: Date.now(), fps: null, frameMs: null }
  if (kind === 'shaders') {
    shaderStats = { translated: null, total: null, cached: null, pipelines: null }
    shaderPipelineSum = 0
  }
}

function ingestLogMetrics(line: LogLine): void {
  const text = line.text
  if (process?.active && process.kind === 'play') {
    const fpsMatch = text.match(/\b(\d+(?:\.\d+)?)\s*fps(?:,\s*(\d+(?:\.\d+)?)\s*ms\/frame)?/i)
    if (fpsMatch) {
      const fps = Number.parseFloat(fpsMatch[1])
      if (Number.isFinite(fps)) telemetry.fps = fps
      if (fpsMatch[2]) {
        const ms = Number.parseFloat(fpsMatch[2])
        if (Number.isFinite(ms)) telemetry.frameMs = ms
      }
      updateHeroLiveReadout()
      updateTopbarLiveChip()
    }
  }

  if (process?.active && process.kind === 'shaders') {
    let changed = false
    const prog = text.match(/PROGRESS\s+(\d+)\/(\d+)/i)
    if (prog) {
      shaderStats.translated = Number.parseInt(prog[1], 10)
      shaderStats.total = Number.parseInt(prog[2], 10)
      changed = true
    }
    const progs = text.match(/programs\s+(\d+)\s+translated\s+of\s+(\d+)/i)
    if (progs) {
      shaderStats.translated = Number.parseInt(progs[1], 10)
      shaderStats.total = Number.parseInt(progs[2], 10)
      changed = true
    }
    const cachedKv = text.match(/(?:cached|cache\s*hits?)[=:\s]+(\d+)/i)
    if (cachedKv) {
      shaderStats.cached = Number.parseInt(cachedKv[1], 10)
      changed = true
    } else {
      const dups = text.match(/containers\s+\d+\s+\((\d+)\s+duplicates?\s+skipped\)/i)
      if (dups) {
        shaderStats.cached = Number.parseInt(dups[1], 10)
        changed = true
      }
    }
    const pipeKv = text.match(/pipelines[=:\s]+(\d+)/i)
    if (pipeKv) {
      shaderStats.pipelines = Number.parseInt(pipeKv[1], 10)
      changed = true
    } else {
      const dxilPipe = text.match(/(\d+)\s+pipelines\b/i)
      if (dxilPipe) {
        shaderPipelineSum += Number.parseInt(dxilPipe[1], 10)
        shaderStats.pipelines = shaderPipelineSum
        changed = true
      }
    }
    if (changed) updateShaderDrawer()
  }
}

/* ============================================================================
 * Chrome, Navigation & Live Indicator Updates
 * ============================================================================ */

function getPageTitleHtml(): string {
  if (tab !== 'Play') return esc(t(pages.find(page => page.id === tab)?.label ?? tab))
  if (process?.active && process.kind === 'play') return tx('Playing')
  if (process?.active && process.kind === 'shaders') return esc(t('Prepare Shaders'))
  if (!ready) return tx('Set up Beer')
  return esc(t('Ready to play'))
}

function getTopbarSubtitle(): string {
  switch (tab) {
    case 'Play':
      return ready
        ? t('Changes save automatically')
        : t('Finish the steps in the list, then press Play.')
    case 'Fix': {
      const verified = packages.filter(p => p.status === 'Verified').length
      return runtimesChecked
        ? `${t('Check your PC for common problems.')} · ${t('{0} / {1} verified · SHA-256', verified, packages.length)}`
        : t('Check your PC for common problems.')
    }
    case 'More':
      return moreTab === 'log'
        ? t('{0} lines captured', logLines.length.toLocaleString(getLanguage()))
        : t('Saves automatically. Restart the game to apply changes.')
    default:
      return t('Saves automatically. Restart the game to apply changes.')
  }
}

function updateTopbarLiveChip(): void {
  const chip = el('topbar-live-chip')
  if (!chip) return
  if (process?.active) {
    chip.hidden = false
    const label = el('topbar-live-label')
    if (label) {
      if (process.kind === 'play') {
        const elapsed = telemetry.startedAt ? formatDuration(Date.now() - telemetry.startedAt) : '00:00'
        const fpsPart = telemetry.fps != null ? ` · ${telemetry.fps.toFixed(0)} FPS` : ''
        label.textContent = t('Running {0}{1}', elapsed, fpsPart)
      } else if (process.kind === 'shaders') {
        const pct =
          process.done != null && process.total != null && process.total > 0
            ? ` ${Math.round((Math.min(process.done, process.total) / process.total) * 100)}%`
            : ''
        label.textContent = t('Shaders{0}', pct)
      } else {
        label.textContent = t('NV Profile…')
      }
    }
  } else if (runtimeBusy) {
    chip.hidden = false
    const label = el('topbar-live-label')
    if (label) label.textContent = runtimeProgress?.message ? t('Installing · {0}', backendText(runtimeProgress.message)) : t('Installing runtimes…')
  } else {
    chip.hidden = true
  }
}

function updatePaletteTrigger(): void {
  const active = detectActivePreset(config.theme)
  const custom = hasCustomTokenOverrides(config.theme)
  const preset = getPreset(active)
  const resolved = resolveEffectiveTokens(config.theme)
  const nameEl = el('palette-trigger-name')
  const swatchesEl = el('palette-trigger-swatches')
  if (nameEl) nameEl.textContent = custom ? t('{0} (Custom)', t(preset.name)) : t(preset.name)
  if (swatchesEl) {
    swatchesEl.innerHTML = [resolved.bg, resolved.surface, resolved.accent]
      .map(c => `<span class="swatch-dot" style="background:${c}"></span>`)
      .join('')
  }
  for (const btn of document.querySelectorAll<HTMLButtonElement>('.theme-chip[data-preset]')) {
    btn.setAttribute('aria-pressed', String(btn.dataset.preset === active && !custom))
  }
}

function updateChrome(): void {
  for (const btn of document.querySelectorAll<HTMLButtonElement>('[data-tab]')) {
    const selected = btn.dataset.tab === tab
    btn.setAttribute('aria-selected', String(selected))
    btn.tabIndex = selected ? 0 : -1
  }

  updateFixBadge()

  const consoleDot = el('nav-dot-console')
  if (consoleDot) consoleDot.hidden = !process?.active

  const statusDot = el('rail-status-dot')
  const statusText = el('rail-status-text')
  if (statusDot && statusText) {
    statusDot.className = 'dot'
    if (stopping) {
      statusDot.classList.add('warn')
      statusText.textContent = t('Stopping…')
    } else if (process?.active) {
      statusDot.classList.add('live')
      if (process.kind === 'play') {
        const elapsed = telemetry.startedAt ? formatDuration(Date.now() - telemetry.startedAt) : '00:00'
        statusText.textContent = t('Running · {0}', elapsed)
      } else if (process.kind === 'shaders') {
        const pct =
          process.done != null && process.total != null && process.total > 0
            ? ` · ${Math.round((Math.min(process.done, process.total) / process.total) * 100)}%`
            : ''
        statusText.textContent = t('Shaders{0}', pct)
      } else {
        statusText.textContent = t('NV Profile…')
      }
    } else if (starting) {
      statusDot.classList.add('live')
      statusText.textContent = t('Starting…')
    } else if (updateInstalling) {
      statusDot.classList.add('live')
      statusText.textContent = t('Updating…')
    } else if (runtimeBusy) {
      statusDot.classList.add('live')
      statusText.textContent = t('Installing…')
    } else if (process?.failed) {
      statusDot.classList.add('danger')
      statusText.textContent = t('Last run failed')
    } else if (ready) {
      statusDot.classList.add('ok')
      statusText.textContent = t('Ready to play')
    } else {
      statusDot.classList.add('warn')
      statusText.textContent = t('Setup required')
    }
  }

  const titleEl = el('topbar-title')
  const metaEl = el('topbar-meta')
  if (titleEl) titleEl.innerHTML = getPageTitleHtml()
  if (metaEl) metaEl.textContent = getTopbarSubtitle()
  updateTopbarLiveChip()
  updatePaletteTrigger()

  const quickLaunch = el<HTMLButtonElement>('topbar-launch')
  if (quickLaunch) {
    const isRunning = !!process?.active
    const label = isRunning
      ? stopping
        ? process?.kind === 'play' ? t('Stopping…') : t('Canceling…')
        : process?.kind === 'play' ? t('Stop') : t('Cancel')
      : starting
        ? t('Starting…')
        : t('Play')
    quickLaunch.innerHTML = `${isRunning ? icons.stop : icons.play}<span>${esc(label)}</span>`
    quickLaunch.classList.toggle('is-running', isRunning)
    quickLaunch.disabled = stopping || starting || runtimeBusy || updateInstalling || (!isRunning && !ready)
    quickLaunch.title = !isRunning && !ready ? t('Finish the steps on Home first') : ''
  }

  updateHeroButtons()
  updateShaderDrawer()
  updateSyncPill()
  drawUpdateUi()

  for (const btn of document.querySelectorAll<HTMLButtonElement>('[data-process]')) {
    btn.disabled = isBusyProcess() || runtimeBusy || updateInstalling || !config.paths.beerExe
  }
  for (const btn of document.querySelectorAll<HTMLButtonElement>('[data-runtime]')) {
    btn.disabled = isBusyProcess() || runtimeBusy || updateInstalling || btn.dataset.unavailable === 'true'
  }
  for (const btn of document.querySelectorAll<HTMLButtonElement>('[data-action="install-dlss-fg"]')) {
    btn.disabled = isBusyProcess() || runtimeBusy || updateInstalling || !config.paths.beerExe
  }
}

/* ============================================================================
 * Shared Control Renderers (Clean Flat Hairline Rows)
 * ============================================================================ */

function formatChoiceLabel(value: string): string {
  if (TITLE_CASE[value]) return t(TITLE_CASE[value])
  if (/^\d+x\d+$/.test(value)) return value.replace('x', '×')
  return t(value.charAt(0).toUpperCase() + value.slice(1))
}

/** A Resolution choice, with its shape when it is not 16:9: `3440×1440 · 21:9`. */
function resolutionLabel(value: string): string {
  const size = /^(\d+)x(\d+)$/.exec(value)
  if (!size) return formatChoiceLabel(value)
  const shape = Number(size[1]) / Number(size[2])
  const name = Math.abs(shape - 1.6) < 0.03 ? '16:10' : shape > 3 ? '32:9' : shape > 2.2 ? '21:9' : ''
  return formatChoiceLabel(value) + (name ? ' · ' + name : '')
}

function renderSegmentedHtml(
  kind: 'setting' | 'option',
  key: string,
  current: string,
  options: SegmentedOption[],
  disabled = false,
): string {
  const label = kind === 'setting' ? definitions.get(key)?.label : launchFields.find(f => f.key === key)?.label
  return `<div class="segmented" role="radiogroup" aria-label="${tx(label ?? key)}">${options
    .map(opt => {
      const pressed = opt.matches ? opt.matches.includes(current) : current === opt.value
      const isDisabled = disabled || Boolean(opt.disabled)
      const titleAttr = opt.title ? ` title="${tx(opt.title)}"` : ''
      return `<button type="button" class="seg-btn" data-seg-kind="${kind}" data-seg-key="${esc(key)}" data-seg-value="${esc(opt.value)}" aria-pressed="${pressed}"${titleAttr}${isDisabled ? ' disabled' : ''}>${esc(t(opt.label))}</button>`
    })
    .join('')}</div>`
}

function formatSliderReadout(
  key: string,
  val: string,
): { text: string; isDefault: boolean; index: number; min: number; max: number; pct: number } {
  if (key === 'upscaler_sharpening') {
    const steps = ['off', '0.1', '0.2', '0.3', '0.4', '0.5', '0.6', '0.7', '0.8', '0.9', '1']
    if (val === 'default') return { text: t('Auto (0.2)'), isDefault: true, index: 2, min: 0, max: 10, pct: 20 }
    if (val === 'off') return { text: t('Off'), isDefault: false, index: 0, min: 0, max: 10, pct: 0 }
    const idx = Math.max(0, steps.indexOf(val))
    const numeric = Number.parseFloat(val)
    return {
      text: Number.isFinite(numeric) ? numeric.toFixed(1) : val,
      isDefault: false,
      index: idx,
      min: 0,
      max: 10,
      pct: (idx / 10) * 100,
    }
  }
  if (val === 'default') {
    return { text: t('Auto (2.40)'), isDefault: true, index: 15, min: 0, max: 30, pct: 50 }
  }
  const num = Number.parseInt(val, 10)
  const clamped = Number.isFinite(num) ? Math.min(30, Math.max(0, num)) : 15
  const gammaVal = (clamped * 0.0533 + 1.6).toFixed(2)
  return {
    text: `${clamped} · ${gammaVal}γ`,
    isDefault: false,
    index: clamped,
    min: 0,
    max: 30,
    pct: (clamped / 30) * 100,
  }
}

function defaultResolutionLabel(): string {
  return isSeriesS()
    ? t('Default ({0} · {1})', '1920×1080', 'Series S')
    : t('Default ({0} · {1})', '3840×2160', 'Series X')
}

function renderResolutionSelectHtml(id: string): string {
  const resDef = definitions.get('resolution')
  const choices = resDef?.choices ?? ['1280x720', '1600x900', '1920x1080', '2560x1440', '3840x2160']
  const current = config.launch.resolution
  const opts: [string, string][] = [
    ['default', defaultResolutionLabel()],
    ...choices.map(c => [c, resolutionLabel(c)] as [string, string]),
  ]
  return `
    <div class="select-wrap">
      <select id="${id}" class="select-native" data-option="resolution">
        ${opts.map(([v, l]) => `<option value="${esc(v)}"${current === v ? ' selected' : ''}>${tx(l)}</option>`).join('')}
      </select>
      <span class="select-chevron">${icons.chevron}</span>
    </div>`
}

function isSeriesS(): boolean {
  return config.launch.console === 'series-s'
}

function nativeAvailable(): boolean {
  return allowsNative(config.launch.console, config.launch.resolution, settingValue('upscaler'), isNvidiaGpu())
}

// Keep a saved Native preference when changing profile or resolution. Display
// the effective fallback without silently overwriting the player's INI.
function displayChoice(key: string): string {
  const value = settingValue(key)
  return key === 'upscaler_mode' && value === 'native' && !nativeAvailable() ? 'quality' : value
}

function choicesFor(key: string, choices: string[]): string[] {
  return key === 'upscaler_mode' && !nativeAvailable() ? choices.filter(c => c !== 'native') : choices
}

function renderUpscalerModeSelectHtml(id: string, disabled = false): string {
  const def = definitions.get('upscaler_mode')
  const choices = choicesFor('upscaler_mode', def?.choices ?? ['native', 'ultra quality', 'quality', 'balanced', 'performance', 'ultra performance'])
  const current = displayChoice('upscaler_mode')
  const { console: profile, resolution } = config.launch
  const backend = settingValue('upscaler')
  const opts = ['default', ...choices].map(mode => {
    const label = mode === 'default' ? t('Auto') : formatChoiceLabel(mode)
    const size = renderDimensions(profile, resolution, mode, backend, isNvidiaGpu())
    return [mode, size ? `${label} · \u2066${size}\u2069` : label]
  })
  return `
    <div class="select-wrap">
      <select id="${id}" class="select-native" data-setting="upscaler_mode"${disabled ? ' disabled' : ''}>
        ${opts.map(([v, l]) => `<option value="${esc(v)}"${current === v ? ' selected' : ''}>${esc(l)}</option>`).join('')}
      </select>
      <span class="select-chevron">${icons.chevron}</span>
    </div>`
}

/* ============================================================================
 * PLAY VIEW (First-Run 2-Step Setup OR Ready Quick-Launch + Quick Graphics)
 * ============================================================================ */

// The Play/Stop button lives in the footer (updateChrome); the Play page only shows live stats.
function updateHeroButtons(): void {
  updateHeroLiveReadout()
}

function updateHeroLiveReadout(): void {
  const box = el('hero-telemetry')
  if (!box) return
  const show = !!process?.active && process.kind === 'play'
  box.hidden = !show
  if (!show) return

  const elapsedEl = el('telemetry-elapsed')
  const fpsEl = el('telemetry-fps')
  const msEl = el('telemetry-ms')
  if (elapsedEl) {
    elapsedEl.textContent = telemetry.startedAt ? formatDuration(Date.now() - telemetry.startedAt) : '00:00'
  }
  if (fpsEl) {
    fpsEl.innerHTML = telemetry.fps != null ? `${telemetry.fps.toFixed(1)}<small>FPS</small>` : '—'
  }
  if (msEl) {
    msEl.innerHTML = telemetry.frameMs != null ? `${telemetry.frameMs.toFixed(1)}<small>${tx('ms')}</small>` : '—'
  }
}

function updateShaderDrawer(): void {
  const drawer = el('shader-drawer')
  if (!drawer) return
  const show = !!process?.active && process.kind === 'shaders'
  drawer.hidden = !show
  if (!show || !process) return

  const msgEl = el('shader-msg')
  const pctEl = el('shader-pct')
  const track = el('shader-track')
  const fill = el('shader-fill')
  const cTrans = el('shader-c-translated')
  const cCached = el('shader-c-cached')
  const cPipes = el('shader-c-pipelines')
  const cElapsed = el('shader-c-elapsed')
  const cancelBtn = el<HTMLButtonElement>('shader-cancel')

  const done = process.done ?? shaderStats.translated
  const total = process.total ?? shaderStats.total
  const hasDeterminate = done != null && total != null && total > 0
  const pct = hasDeterminate ? Math.min(100, Math.round((Math.min(done, total) / total) * 100)) : null

  if (msgEl) {
    if (hasDeterminate) {
      msgEl.textContent = t('Translating shaders · {0} / {1}', done.toLocaleString(getLanguage()), total.toLocaleString(getLanguage()))
    } else if (!process.message || /^preparing shaders$/i.test(process.message.trim()) || /^starting/i.test(process.message.trim())) {
      msgEl.textContent = t('Scanning game shader archives (~1–2 min on first pass)…')
    } else {
      msgEl.textContent = backendText(process.message)
    }
  }
  if (cancelBtn) cancelBtn.disabled = stopping

  if (pctEl) pctEl.textContent = pct != null ? `${pct}%` : '…'
  if (track && fill) {
    track.classList.toggle('indeterminate', !hasDeterminate)
    fill.style.width = pct != null ? `${pct}%` : '34%'
  }

  if (cTrans) {
    cTrans.textContent =
      done != null && total != null ? `${done.toLocaleString(getLanguage())} / ${total.toLocaleString(getLanguage())}` : done != null ? done.toLocaleString(getLanguage()) : '—'
  }
  if (cCached) cCached.textContent = shaderStats.cached != null ? shaderStats.cached.toLocaleString(getLanguage()) : '—'
  if (cPipes) cPipes.textContent = shaderStats.pipelines != null ? shaderStats.pipelines.toLocaleString(getLanguage()) : '—'
  if (cElapsed) {
    cElapsed.textContent = telemetry.startedAt ? formatDuration(Date.now() - telemetry.startedAt) : '00:00'
  }
}

type HomeStep = { id: string; state: 'ok' | 'todo' | 'wait' | 'optional'; title: string; detail: string; action: string }

/** Where each of Home's steps lives, for the link on its title. */
const STEP_ROWS: Record<string, string> = {
  runtimes: 'fix:downloads',
  game: 'path:gameDir',
  beer: 'path:beerExe',
  texpack: 'fix:pc',
  nvheap: 'fix:pc',
  input: 'input',
  truekeys: 'trueKeys',
  trainer: 'trainer',
  saves: 'saves:backup',
}

/** Everything a player has to set before Play, each with the button that sets it. */
function homeSteps(): HomeStep[] {
  const steps: HomeStep[] = []
  const busy = isBusyProcess() || runtimeBusy || updateInstalling

  const needed = neededPackages()
  const missing = needed.filter(p => p.status !== 'Verified')
  if (!config.paths.beerExe) {
    steps.push({ id: 'runtimes', state: 'wait', title: t('Downloads'), detail: t('Choose beer.exe first.'), action: '' })
  } else if (runtimeBusy) {
    steps.push({
      id: 'runtimes',
      state: 'wait',
      title: t('Downloads'),
      detail: runtimeProgress?.message ? backendText(runtimeProgress.message) : t('Installing runtimes…'),
      action: '',
    })
  } else if (!runtimesChecked) {
    steps.push({ id: 'runtimes', state: 'wait', title: t('Downloads'), detail: t('Checking…'), action: '' })
  } else if (missing.length) {
    steps.push({
      id: 'runtimes',
      state: 'todo',
      title: t('Downloads'),
      detail: t('{0} missing: DLSS, frame generation and the other runtimes Beer loads.', missing.length),
      action: `<button type="button" class="btn sm primary" data-runtime="needed" data-unavailable="false"${busy ? ' disabled' : ''}>${icons.download}<span>${tx('Download ({0})', missing.length)}</span></button>`,
    })
  } else {
    steps.push({
      id: 'runtimes',
      state: 'ok',
      title: t('Downloads'),
      detail: t('{0}/{1} runtimes verified', needed.length, needed.length),
      action: `<button type="button" class="btn sm ghost" data-go-row="fix:downloads">${tx('Details')}</button>`,
    })
  }

  const game = pathStates.gameDir
  steps.push(
    game.state === 'ok'
      ? {
          id: 'game',
          state: 'ok',
          title: t('Game folder'),
          detail: config.paths.gameDir,
          action: `<button type="button" class="btn sm ghost" data-pick="gameDir">${tx('Change')}</button>`,
        }
      : {
          id: 'game',
          state: 'todo',
          title: t('Game folder'),
          detail: game.state === 'error' ? backendText(game.detail) : t("The folder that holds the game's executable."),
          action: `<button type="button" class="btn sm primary" data-pick="gameDir">${icons.folder}<span>${tx('Choose Folder')}</span></button>`,
        },
  )

  if (pathStates.beerExe.state !== 'ok') {
    steps.push({
      id: 'beer',
      state: 'todo',
      title: t('Locate beer.exe'),
      detail: pathStates.beerExe.state === 'error' ? backendText(pathStates.beerExe.detail) : t('Found automatically when placed beside the launcher'),
      action: `<button type="button" class="btn sm primary" data-pick="beerExe">${icons.folder}<span>${tx('Browse')}</span></button>`,
    })
  }

  const tables = texpackStatus?.state
  steps.push(
    tables === 'ok'
      ? { id: 'texpack', state: 'ok', title: t('Texture tables'), detail: t('texpack.bin verified.'), action: '' }
      : {
          id: 'texpack',
          state: texpackStatus ? 'todo' : 'wait',
          title: t('Texture tables'),
          detail:
            tables === 'wrong'
              ? t('The texpack.bin found is not the right file. Locate the correct one.')
              : t('Not included with Beer. Get it where you got Beer, then press Browse.'),
          action: `<button type="button" class="btn sm primary" data-action="texpack-locate" title="${tx('Locate texpack.bin')}"${texpackBusy || !config.paths.beerExe ? ' disabled' : ''}>${icons.layers}<span>${texpackBusy ? tx('Checking…') : tx('Browse')}</span></button>`,
        },
  )

  if (nvheap !== null) {
    const set = nvheap?.status === 'ok'
    steps.push({
      id: 'nvheap',
      state: set ? 'ok' : nvheap ? 'todo' : 'wait',
      title: t('NVIDIA shader heap'),
      detail: set
        ? t('Raised for beer.exe.')
        : nvheap?.status === 'info'
          ? t('Could not be checked.')
          : nvheap
            ? t('Gives the driver more shader memory, so the game is not reset with device-removed errors. Asks for administrator approval once.')
            : t('Checking…'),
      action: set
        ? `<button type="button" class="btn sm ghost" data-action="nvheap-check"${nvheapBusy ? ' disabled' : ''}>${tx('Recheck')}</button>`
        : `<button type="button" class="btn sm primary" data-action="nvheap-set" title="${tx('Set NVIDIA heap')}"${nvheapBusy || !config.paths.beerExe ? ' disabled' : ''}>${icons.chip}<span>${nvheapBusy ? tx('Applying…') : tx('Apply')}</span></button>`,
    })
  }

  const input = config.launch.input
  steps.push({
    id: 'input',
    state: input ? 'ok' : 'todo',
    title: t('Input'),
    detail: input ? inputDetail(input) : t('Choose how you play: it sets the button prompts in the game.'),
    action: `<span class="select-wrap input-pick"><select class="select-native" data-option="input" aria-label="${tx('Input')}">
        ${input ? '' : `<option value="" selected disabled>${tx('Choose…')}</option>`}
        ${inputChoices.map(([value, label]) => `<option value="${value}"${value === input ? ' selected' : ''}>${tx(label)}</option>`).join('')}
      </select></span>`,
  })

  const truekeysStep = renderTruekeysStep()
  if (truekeysStep) steps.push(truekeysStep)
  const trainerStep = renderTrainerStep()
  if (trainerStep) steps.push(trainerStep)

  steps.push({
    id: 'saves',
    state: 'optional',
    title: t('Saves'),
    detail: savesSummaryText(),
    action: saveButtons(),
  })
  return steps
}

function renderChecklistInner(): string {
  const steps = homeSteps()
  const required = steps.filter(step => step.state !== 'optional')
  const done = required.filter(step => step.state === 'ok').length
  let number = 0
  return `
    <div class="check-head">
      <h2 class="section-title">${tx('Before you play')}</h2>
      <span class="check-count${done === required.length ? ' is-done' : ''}">${done}/${required.length}</span>
      ${onboarding ? '' : `<button type="button" class="link-btn" data-action="onboarding-open" title="${tx('Set up Beer for this PC')}">${tx('Set up again')}</button>`}
    </div>
    <ol class="check-list">
      ${steps
        .map(step => {
          if (step.state !== 'optional') number++
          const mark = step.state === 'ok' ? icons.check : step.state === 'optional' ? '+' : String(number)
          const row = STEP_ROWS[step.id]
          const title = row
            ? `<button type="button" class="check-link" data-go-row="${esc(row)}" title="${esc(t('Go to {0}', placeOf(row)))}">${esc(step.title)}</button>`
            : `<strong title="${esc(step.title)}">${esc(step.title)}</strong>`
          return `
        <li class="check-step is-${step.state}">
          <span class="check-mark" aria-hidden="true">${mark}</span>
          <div class="check-copy">
            ${title}
            <small title="${esc(step.detail)}">${esc(step.detail)}</small>
          </div>
          <div class="check-action">${step.action}</div>
        </li>`
        })
        .join('')}
    </ol>`
}

function inputLabel(value: string): string {
  return inputChoices.find(([choice]) => choice === value)?.[1] ?? value
}

function inputDetail(value: string): string {
  switch (value) {
    case 'keyboard':
      return t('Key prompts on screen.')
    case 'xbox':
      return t('Xbox button prompts; the mouse pointer is hidden.')
    case 'playstation':
      return t('PlayStation button prompts; the mouse pointer is hidden.')
    default:
      return t('Prompts follow the last button or key you press.')
  }
}

/* Recommended for this PC: picked in recommend.rs from the card, its memory,
 * the threads, the memory and the monitor. */
let recommendBusy = false

function recommendButton(extra = ''): string {
  return `<button type="button" class="link-btn${extra}" data-action="recommended" title="${tx('Recommended settings for this PC')}"${recommendBusy ? ' disabled' : ''}>${icons.spark}<span>${tx('Recommended')}</span></button>`
}

async function applyRecommended(): Promise<void> {
  if (recommendBusy) return
  recommendBusy = true
  try {
    // The base frame rate chosen in the onboarding; the output follows the display.
    const picked = await invoke<Recommendation>('recommended_settings', { choices: { targetFps: config.launch.targetFps || 30 } })
    config.launch.console = picked.console
    config.launch.resolution = picked.resolution
    config.launch.preloadThreads = picked.preloadThreads
    config.launch.dlssPreset = picked.dlssPreset
    config.launch.subrenderWorkers = picked.subrenderWorkers
    config.launch.keptMipsMb = picked.keptMipsMb ?? null
    await saveConfig()
    for (const [key, value] of Object.entries(picked.settings)) {
      if (value === 'default') delete values[key]
      else values[key] = value
      pendingSettingWrites[key] = value
    }
    await flushSettingWrites()
    const parts = [
      picked.console === 'series-x' ? 'Series X' : 'Series S',
      hardware?.monitor && picked.resolution === hardware.monitor.join('x') ? '' : picked.resolution.replace('x', '×'),
      `${UPSCALER_NAMES[picked.settings.upscaler ?? 'dlss'] ?? 'DLSS'} ${t(formatChoiceLabel(picked.settings.upscaler_mode ?? 'quality'))}`,
      picked.settings.ray_reconstruction === 'on' ? t('Ray Reconstruction') : '',
      picked.settings.texture_detail && picked.settings.texture_detail !== 'default' ? `${t('Texture detail')}: ${formatChoiceLabel(picked.settings.texture_detail)}` : '',
      picked.settings.frame_generation === 'off' ? `${t('Frame generation')}: ${t('Off')}` : '',
    ].filter(Boolean)
    let message = t('Recommended for {0}: {1}', picked.basis, parts.join(' · '))
    if (!picked.knownCard) message += '\n' + t('Your graphics card is not in Beer’s list, so a cautious setup was chosen.')
    if (picked.experimental.length) message += '\n' + experimentalNote(picked)
    setNotice(message, false)
  } catch (error) {
    setNotice(error, true)
  } finally {
    recommendBusy = false
    if (tab === 'Play') renderPane()
    else drawPageContent()
  }
}

/** Each upscaler's name, as the onboarding says it. */
const UPSCALER_NAMES: Record<string, string> = { dlss: 'DLSS', fsr: 'FSR', xess: 'XeSS' }

/** The parts of this PC Beer is not tested on yet: their picks are estimates until players report. */
function experimentalNote(picked: Recommendation): string {
  return t('Experimental on this PC: {0}. These picks are estimates; tell us how it runs.', picked.experimental.map(part => t(part)).join(', '))
}

/* The desktop shortcut (shortcut.rs). */
let shortcutOnDesktop = false
let shortcutBusy = false

async function refreshShortcut(): Promise<void> {
  try {
    shortcutOnDesktop = await invoke<boolean>('desktop_shortcut_status')
  } catch {
    shortcutOnDesktop = false
  }
}

async function addShortcut(pickIcon: boolean): Promise<void> {
  let icon: string | null = null
  if (pickIcon) {
    const picked = await open({ multiple: false, directory: false, filters: [{ name: t('Icon'), extensions: ['ico'] }] })
    if (typeof picked !== 'string') return
    icon = picked
  }
  shortcutBusy = true
  if (tab === 'More') drawPageContent()
  try {
    await invoke<string>('desktop_shortcut', { icon })
    shortcutOnDesktop = true
    setNotice(t('Shortcut added: Beer is on your desktop.'), false)
  } catch (error) {
    setNotice(error, true)
  } finally {
    shortcutBusy = false
    if (tab === 'More') drawPageContent()
  }
}

/** The setup a session starts with, as chips under the Home title. */
function presetChips(): string {
  const chips: string[] = []
  if (config.launch.consoleParity) {
    chips.push(t('Console parity'))
    chips.push(config.launch.console === 'series-x' ? 'Series X' : 'Series S')
    return chips.map(chip => `<span class="chip">${esc(chip)}</span>`).join('')
  }
  const up = settingValue('upscaler')
  if (up !== 'default' && up !== 'off') chips.push(`${formatChoiceLabel(up)} ${formatChoiceLabel(displayChoice('upscaler_mode'))}`)
  if (settingValue('ray_reconstruction') === 'on') chips.push(t('Ray Reconstruction'))
  const fg = settingValue('frame_generation')
  if (fg !== 'default' && fg !== 'off') chips.push(t('Frame Gen {0}', formatChoiceLabel(fg)))
  if (settingValue('reflex') === 'on') chips.push('Reflex')
  chips.push(config.launch.console === 'series-x' ? 'Series X' : 'Series S')
  if (config.launch.fastShaderMath) chips.push(t('Fast shader math'))
  return chips.map(chip => `<span class="chip">${esc(chip)}</span>`).join('')
}

function renderMfgBannerOnPlay(): string {
  if (!isNvidiaGpu()) return ''
  const stack = dlssFgStackState()
  const fgVal = settingValue('frame_generation')
  const fgActive = fgVal !== 'default' && fgVal !== 'off'
  const genVal = settingValue('frame_generator')
  const usingDlssFg = fgActive && genVal !== 'fsr' && genVal !== 'xess'

  if (!stack.checked) return ''

  if (stack.streamlineReady && stack.mfgReady) {
    const enabled = config.launch.useMfgUnlocker
    return `
      <div class="mfg-inline-bar">
        <div class="mfg-inline-info">
          <span class="dot ${enabled ? 'ok' : 'hollow'}"></span>
          <span>
            <strong>${tx('Frame gen unlock')} 1.7.3</strong>
            <span class="mfg-inline-sub">${
              enabled
                ? usingDlssFg
                  ? t('Active · DLSS Frame Gen unlocked for RTX 20/30/40')
                  : t('Ready · unlocks DLSS Frame Gen (2×–4×) on RTX 20/30/40')
                : t('Installed but turned off')
            }</span>
          </span>
        </div>
        <div class="mfg-inline-actions">
          ${
            !usingDlssFg
              ? `<button type="button" class="btn sm" data-action="apply-best-preset">${tx('Enable DLSS FG 2×')}</button>`
              : ''
          }
          <label class="switch" title="${tx('Toggle the built-in frame gen unlock')}">
            <input type="checkbox" data-option="useMfgUnlocker"${enabled ? ' checked' : ''}>
            <span class="switch-track"></span>
          </label>
        </div>
      </div>`
  }

  return `
    <div class="mfg-inline-bar is-missing">
      <div class="mfg-inline-info">
        <span class="dot warn"></span>
        <span>
          <strong>${tx('Unlock Native DLSS Frame Generation')}</strong>
          <span class="mfg-inline-sub">${tx('Install Streamline and the built-in frame gen unlock (RTX 20/30/40). Much cleaner than FSR frame generation.')}</span>
        </span>
      </div>
      <div class="mfg-inline-actions">
        <button type="button" class="btn sm primary" data-action="install-dlss-fg">
          ${icons.download}<span>${tx('Install & Unlock')}</span>
        </button>
      </div>
    </div>`
}

function renderXessBannerOnPlay(): string {
  if (!runtimesChecked) return ''
  const up = settingValue('upscaler')
  const fg = settingValue('frame_generation')
  const fgActive = fg !== 'default' && fg !== 'off'
  const gen = settingValue('frame_generator')
  const wantsXess = up === 'xess' || (fgActive && gen === 'xess')
  if (!wantsXess) return ''
  const missing = packages.some(pkg => pkg.id === 'xess' && pkg.status === 'Missing')
  if (!missing) return ''
  const unavailable = !config.paths.beerExe
  const disabled = unavailable || runtimeBusy || isBusyProcess() || updateInstalling
  return `
    <div class="mfg-inline-bar is-missing">
      <div class="mfg-inline-info">
        <span class="dot warn"></span>
        <span>
          <strong>${tx('Intel XeSS 3.0.2 Runtime Required')}</strong>
          <span class="mfg-inline-sub">${tx('Download verified Intel XeSS SR + Frame Gen + XeLL DLLs in one click.')}</span>
        </span>
      </div>
      <div class="mfg-inline-actions">
        <button type="button" class="btn sm primary" data-runtime="xess" data-unavailable="${unavailable}"${disabled ? ' disabled' : ''}>
          ${icons.download}<span>${tx('Install XeSS')}</span>
        </button>
      </div>
    </div>`
}

function renderQuickGraphicsInner(): string {
  const up = settingValue('upscaler')
  const fg = settingValue('frame_generation')
  const fgOff = fg === 'default' || fg === 'off'
  const gen = settingValue('frame_generator')

  const row = (label: string, hint: string, control: string): string => `
      <div class="quick-item">
        <div class="quick-copy">
          <span class="quick-label">${label}</span>
          <small class="quick-hint">${hint}</small>
        </div>
        <div class="quick-pair">${control}</div>
      </div>`

  return `
    <div class="quick-grid">
      ${row(
        t('Console profile'),
        t('Series S uses less video memory. Series X shows more detail.'),
        renderSegmentedHtml('option', 'console', config.launch.console, [
          { value: 'series-s', label: 'Series S' },
          { value: 'series-x', label: 'Series X' },
        ]),
      )}
      ${row(t('Resolution'), t('Size of the game window.'), renderResolutionSelectHtml('quick-resolution'))}
      ${row(
        t(rowLabel('upscaler', 'Upscaler')),
        displayChoice('upscaler_mode') !== settingValue('upscaler_mode') && up !== 'off'
          ? t('DLAA is unavailable with these settings. Using Quality.')
          : t('Boosts FPS by rendering fewer pixels.'),
        renderSegmentedHtml('setting', 'upscaler', up, segmentedTitleControls.upscaler) +
          renderUpscalerModeSelectHtml('quick-upscaler-mode', up === 'off'),
      )}
      ${row(
        t(rowLabel('frame_generation', 'Frame generation')),
        !fgOff && gen === 'xess' && !isIntelGpu()
          ? t('Intel XeSS runs at 2× on NVIDIA/AMD (3×/4× require Intel Arc).')
          : !fgOff && gen === 'fsr'
            ? t('AMD FSR inserts 1 generated frame (2×) on any GPU.')
            : t('Adds extra frames for smoother motion.'),
        renderSegmentedHtml('setting', 'frame_generation', fg, frameGenerationOptions()) +
          renderSegmentedHtml('setting', 'frame_generator', gen, segmentedTitleControls.frame_generator, fgOff),
      )}
      ${row(
        t(definitions.get('frame_rate')?.label ?? 'FPS cap'),
        fpsCapLifted()
          ? t('Frame pacing Off and Smooth remove this cap.')
          : t('Highest frame rate the game runs at.'),
        renderSegmentedHtml('setting', 'frame_rate', settingValue('frame_rate'), segmentedTitleControls.frame_rate, fpsCapLifted()),
      )}
    </div>
    ${renderXessBannerOnPlay()}
    ${renderMfgBannerOnPlay()}`
}

function updateQuickGraphics(): void {
  const host = el('quick-graphics-body')
  if (host) host.innerHTML = renderQuickGraphicsInner()
  updateChrome()
}

function renderFactsBarInner(): string {
  const gpuShort = compactGpuName(hardware?.gpu)
  const vram = hardware?.vramBytes != null ? formatBytes(hardware.vramBytes) : ''
  const gpuLine = vram ? `${gpuShort} · ${vram}` : gpuShort
  const gameName = config.paths.gameDir ? baseName(config.paths.gameDir) : t('Not set')
  const needed = neededPackages()
  const verifiedCount = needed.filter(p => p.status === 'Verified').length
  const totalCount = needed.length
  const rtOk = runtimesChecked && verifiedCount === totalCount
  const rtLabel = !runtimesChecked
    ? t('Checking runtimes…')
    : rtOk
      ? t('{0}/{1} runtimes verified', verifiedCount, totalCount)
      : t('Missing runtimes: {0}', totalCount - verifiedCount)

  return `
    <span class="fact-item" title="${esc(hardware?.gpu ?? '')}">
      <span class="dot ok"></span>
      <span>${esc(gpuLine)}</span>
    </span>
    <button type="button" class="fact-item clickable" data-go-row="path:gameDir" title="${esc(config.paths.gameDir)}">
      ${icons.folder}
      <span>${esc(gameName)}</span>
    </button>
    <button type="button" class="fact-item clickable" data-go-row="fix:downloads">
      <span class="dot ${!runtimesChecked ? 'hollow' : rtOk ? 'ok' : 'warn'}"></span>
      <span>${esc(rtLabel)}</span>
    </button>`
}

function updateFactsBar(): void {
  const bar = el('play-facts')
  if (bar) bar.innerHTML = renderFactsBarInner()
  const checklist = el('home-checklist')
  if (checklist) checklist.innerHTML = renderChecklistInner()
  const onboard = el('onboard-checklist')
  if (onboard) onboard.innerHTML = renderChecklistInner()
}

function renderPlay(): string {
  const playing = !!process?.active && process.kind === 'play'
  const kicker = playing ? t('Playing') : ready ? t('Ready') : t('Setup required')
  return `
    <div class="home-grid">
      <section class="home-hero" aria-label="${tx('Play')}">
        <div class="hero-top">
          <span class="hero-kicker"><span class="dot ${playing ? 'live' : ready ? 'ok' : 'warn'}"></span>${esc(kicker)}</span>
          <h2 class="hero-title">${ready ? tx('Ready to play') : tx('Set up Beer')}</h2>
          <p class="hero-sub">${ready ? tx('Press Play below. Shaders are translated on the first start, so the first load takes longer.') : tx('Finish the steps in the list, then press Play.')}</p>
        </div>
        <div class="chip-row" aria-label="${tx('Current setup')}">${presetChips()}</div>
        <section class="live-panel" id="hero-telemetry" aria-label="${tx('Live game stats')}" hidden>
          <div class="live-stat">
            <span class="live-stat-label">${tx('Frame rate')}</span>
            <span class="live-stat-val" id="telemetry-fps">—</span>
          </div>
          <div class="live-stat">
            <span class="live-stat-label">${tx('Frame time')}</span>
            <span class="live-stat-val" id="telemetry-ms">—</span>
          </div>
          <div class="live-stat">
            <span class="live-stat-label">${tx('Session')}</span>
            <span class="live-stat-val" id="telemetry-elapsed">00:00</span>
          </div>
        </section>
        <div class="shader-drawer" id="shader-drawer" aria-label="${tx('Shader preparation')}" hidden>
          <div class="shader-drawer-top">
            <div class="shader-drawer-title">
              <span class="dot live"></span>
              <span>${tx('Preparing Shaders')}</span>
              <span class="shader-drawer-msg" id="shader-msg">${tx('Starting…')}</span>
            </div>
            <div class="shader-drawer-right">
              <span class="shader-pct" id="shader-pct">…</span>
              <button type="button" class="btn sm" id="shader-cancel" data-action="stop-process">${tx('Cancel')}</button>
            </div>
          </div>
          <div class="progress-track indeterminate" id="shader-track" role="progressbar" aria-label="${tx('Shader preparation progress')}">
            <div class="progress-fill" id="shader-fill"></div>
          </div>
          <dl class="shader-counters">
            <div class="shader-counter"><dt>${tx('Translated')}</dt><dd id="shader-c-translated">—</dd></div>
            <div class="shader-counter"><dt>${tx('Cached')}</dt><dd id="shader-c-cached">—</dd></div>
            <div class="shader-counter"><dt>${tx('Pipelines')}</dt><dd id="shader-c-pipelines">—</dd></div>
            <div class="shader-counter"><dt>${tx('Elapsed')}</dt><dd id="shader-c-elapsed">00:00</dd></div>
          </dl>
        </div>
        <footer class="facts-bar" id="play-facts">${renderFactsBarInner()}</footer>
      </section>

      <section class="home-checklist" id="home-checklist" aria-label="${tx('Before you play')}">${renderChecklistInner()}</section>

      <section class="quick-card home-quick" aria-label="${tx('Quick graphics settings')}">
        <div class="section-head">
          <h2 class="section-title">${tx('Quick settings')}</h2>
          <span class="section-actions">
            ${recommendButton()}
            <button type="button" class="link-btn" data-tab="Graphics">
              <span>${tx('All settings')}</span>${icons.arrowRight}
            </button>
          </span>
        </div>
        <div id="quick-graphics-body">${renderQuickGraphicsInner()}</div>
      </section>
    </div>`
}

/* ============================================================================
 * SETTINGS VIEW (tabs, flat rows, auto-save)
 * ============================================================================ */

/** A row's name: the plainer one where the option's own is technical. */
function rowLabel(key: string, fallback: string): string {
  return LABEL_OVERRIDES.get(key) ?? fallback
}

/** A description's first sentence for the row's one line, and the whole text when there is more to it. */
function splitHelp(text: string): { line: string; more: string } {
  const match = /^(.+?[.!?。！？])(?:\s+|(?<=[。！？]))(?=\S)/u.exec(text)
  if (match && match[1].length < text.trim().length) return { line: match[1], more: text }
  return { line: text, more: text.length > 90 ? text : '' }
}

/** The start side of a row: its name (a label for `forId`), the changed dot, a "?" with the longer help, and one line of description. */
function rowInfoHtml(opts: { label: string; desc?: string; help?: string; helpHtml?: string; forId?: string; extra?: string; dot?: boolean }): string {
  const { line, more } = splitHelp(opts.desc ?? '')
  const help = opts.helpHtml ? ' ' : opts.help ?? more
  const name = opts.forId
    ? `<label class="setting-label" for="${esc(opts.forId)}">${esc(opts.label)}</label>`
    : `<span class="setting-label">${esc(opts.label)}</span>`
  return `
      <div class="setting-info">
        <div class="setting-label-row">
          ${name}
          ${opts.dot === false ? '' : `<span class="mod-dot" title="${tx('Modified from default')}"></span>`}
          ${help ? `<span class="help-wrap"><button type="button" class="help-q" data-help-toggle="1" aria-expanded="false" aria-label="${esc(t('More about {0}', opts.label))}">?</button><span class="help-pop" role="tooltip">${opts.helpHtml ?? esc(help)}</span></span>` : ''}
          ${opts.extra ?? ''}
        </div>
        ${line ? `<p class="setting-desc" title="${esc(opts.desc)}">${esc(line)}</p>` : ''}
      </div>`
}

/** A row's Auto with what it does ("Auto (On)", "Auto (60)") where that fits a button; a
 *  field of the game's own left at Auto keeps the game's own value. */
function autoLabel(def: Definition): string {
  const detail = def.defaultDetail
  if (!detail) return t('Auto ({0})', t("Game's own"))
  return detail.length <= 8 ? t('Auto ({0})', formatChoiceLabel(detail)) : t('Auto')
}

function renderTitleSettingRow(def: Definition): string {
  const isRes = def.launchOnly && def.key === 'resolution'
  const current = isRes ? config.launch.resolution : displayChoice(def.key)
  const modified = isRes ? isLaunchModified('resolution') : isTitleModified(def.key)
  const dim = getFieldDimState(def.key)
  const id = 'setting-' + def.key
  const desc = dim.disabled && dim.offHint ? dim.offHint
    : def.key === 'upscaler_mode' && isSeriesS() && !nativeAvailable()
      ? 'Series S DLAA requires DLSS and a resolution up to 2560×1440.'
      : friendlyDescriptions[def.key] ?? def.description

  let controlHtml = ''
  let cellClass = 'setting-control-cell'

  if (!isRes && (def.key === 'upscaler_sharpening' || def.key === 'gamma')) {
    const sl = formatSliderReadout(def.key, current)
    controlHtml = `
      <div class="slider-control">
        <input type="range" id="${id}" class="slider-input ${sl.isDefault ? 'is-default' : ''}"
          data-slider="${esc(def.key)}" min="${sl.min}" max="${sl.max}" step="1" value="${sl.index}"
          style="--fill:${sl.pct}%" aria-label="${tx(def.label)}"${dim.disabled ? ' disabled' : ''}>
        <span class="slider-readout ${sl.isDefault ? 'is-default' : ''}" id="slider-readout-${esc(def.key)}">${esc(sl.text)}</span>
      </div>`
  } else if (def.key === 'upscaler_mode') {
    cellClass += ' wide'
    controlHtml = renderUpscalerModeSelectHtml(id, dim.disabled)
  } else if (!isRes && segmentedTitleControls[def.key]) {
    const segOptions = (def.key === 'frame_generation' ? frameGenerationOptions() : segmentedTitleControls[def.key])
      .map(opt => (opt.value === 'default' && opt.label === 'Auto' ? { ...opt, label: autoLabel(def) } : opt))
    controlHtml = renderSegmentedHtml('setting', def.key, current, segOptions, dim.disabled)
  } else if (!isRes && isBinarySwitchDef(def)) {
    controlHtml = renderSegmentedHtml(
      'setting',
      def.key,
      current,
      [
        { value: 'default', label: autoLabel(def) },
        { value: 'off', label: t('Off') },
        { value: 'on', label: t('On') },
      ],
      dim.disabled,
    )
  } else {
    cellClass += ' wide'
    const defaultLabel = isRes
      ? defaultResolutionLabel()
      : def.defaultDetail
        ? t('Auto ({0})', formatChoiceLabel(def.defaultDetail))
        : t('Auto')
    const opts: [string, string][] = [
      ['default', defaultLabel],
      ...def.choices.map(choice => [choice, isRes ? resolutionLabel(choice) : formatChoiceLabel(choice)] as [string, string]),
    ]
    const attr = isRes ? 'data-option="resolution"' : `data-setting="${esc(def.key)}"`
    controlHtml = `
      <div class="select-wrap">
        <select id="${id}" class="select-native" ${attr}${dim.disabled ? ' disabled' : ''}>
          ${opts.map(([v, l]) => `<option value="${esc(v)}"${current === v ? ' selected' : ''}>${tx(l)}</option>`).join('')}
        </select>
        <span class="select-chevron">${icons.chevron}</span>
      </div>`
  }

  const label = t(rowLabel(def.key, def.label))
  return `
    <div class="setting-row ${modified ? 'is-modified' : ''} ${dim.disabled ? 'is-dimmed' : ''}" data-row-key="${esc(def.advanced ? 'raw:' + def.key : def.key)}">
      ${rowInfoHtml({ label, desc: def.advanced ? '' : t(desc), help: def.advanced ? t(def.description) : undefined, forId: id })}
      <div class="${cellClass}">
        <button type="button" class="btn sm icon-only ghost revert-btn"
          data-revert-kind="${isRes ? 'option' : 'setting'}" data-revert-key="${esc(def.key)}"
          title="${tx('Reset {0}', label)}" aria-label="${tx('Reset {0}', label)}"${dim.disabled ? ' disabled' : ''}>${icons.revert}</button>
        ${controlHtml}
      </div>
    </div>`
}

function renderLaunchFieldRow(field: LaunchFieldMeta): string {
  const id = field.control === 'dll' ? 'path-mfgUnlocker' : 'option-' + field.key
  const val = config.launch[field.key]
  const modified = isLaunchModified(field.key)
  const dim = getFieldDimState(field.key)

  let desc = dim.disabled && dim.offHint ? dim.offHint : field.description
  let extraAction = ''

  if (field.key === 'useMfgUnlocker' && !dim.disabled) {
    const stack = dlssFgStackState()
    if (stack.checked) {
      if (!stack.streamlineReady || !stack.mfgReady) {
        desc = t('Requires Streamline and the frame generation unlocker.')
        extraAction = `<button type="button" class="btn sm primary" data-action="install-dlss-fg">${icons.download}<span>${tx('Install')}</span></button>`
      }
    }
  }

  if (field.control === 'dll') {
    const strVal = String(val ?? '')
    return `
      <div class="setting-row is-path-row ${modified ? 'is-modified' : ''}" data-row-key="${esc(field.key)}">
        <div class="setting-path-head">
          <div class="setting-info">
            <div class="setting-label-row">
              <label class="setting-label" for="${id}">${tx(field.label)}</label>
              <span class="mod-dot" title="${tx('Modified from default')}"></span>
            </div>
            <p class="setting-desc">${tx(desc)}</p>
          </div>
          <button type="button" class="btn sm icon-only ghost revert-btn"
            data-revert-kind="option" data-revert-key="${esc(field.key)}"
            title="${tx('Clear {0}', t(field.label))}" aria-label="${tx('Clear {0}', t(field.label))}">${icons.revert}</button>
        </div>
        <div class="path-input-group">
          <input class="input" id="${id}" data-path="mfgUnlocker" spellcheck="false"
            value="${esc(strVal)}" placeholder="${tx('Auto · uses built-in mfg/MFGUnlocker.dll')}" title="${esc(strVal)}">
          ${strVal ? `<button type="button" class="btn sm icon-only ghost" data-clear-path="mfgUnlocker" title="${tx('Clear override')}" aria-label="${tx('Clear override')}">${icons.close}</button>` : ''}
          <button type="button" class="btn sm" data-pick="mfgUnlocker">${icons.folder}<span>${tx('Browse')}</span></button>
        </div>
      </div>`
  }

  let controlHtml = ''
  let cellClass = 'setting-control-cell'

  if (field.control === 'segmented' && field.choices) {
    controlHtml = renderSegmentedHtml(
      'option',
      field.key,
      String(val),
      field.choices.map(([v, l]) => ({ value: v, label: l })),
      dim.disabled,
    )
  } else if (field.control === 'select' && field.choices) {
    cellClass += ' wide'
    controlHtml = `
      <div class="select-wrap">
        <select id="${id}" class="select-native" data-option="${esc(field.key)}"${dim.disabled ? ' disabled' : ''}>
          ${field.choices.map(([v, l]) => `<option value="${esc(v)}"${String(val) === v ? ' selected' : ''}>${esc(t(l))}</option>`).join('')}
        </select>
        <span class="select-chevron">${icons.chevron}</span>
      </div>`
  } else if (field.control === 'toggle') {
    controlHtml = `
      ${extraAction}
      <label class="switch">
        <input id="${id}" type="checkbox" data-option="${esc(field.key)}"${val ? ' checked' : ''}${dim.disabled ? ' disabled' : ''}>
        <span class="switch-track"></span>
      </label>`
  } else {
    cellClass += ' num-cell'
    controlHtml = `
      <div class="num-wrap ${field.unit ? 'has-unit' : ''}">
        <input id="${id}" class="input" type="number" data-option="${esc(field.key)}"
          value="${val == null ? '' : esc(val)}"
          ${field.min != null ? `min="${field.min}"` : ''}
          ${field.max != null ? `max="${field.max}"` : ''}
          step="${field.control === 'integer' ? '1' : 'any'}"
          placeholder="${esc(t(field.placeholder ?? ''))}"${dim.disabled ? ' disabled' : ''}>
        ${field.unit ? `<span class="num-unit">${esc(field.unit)}</span>` : ''}
      </div>`
  }

  const label = t(rowLabel(field.key, field.label))
  return `
    <div class="setting-row ${modified ? 'is-modified' : ''} ${dim.disabled ? 'is-dimmed' : ''}" data-row-key="${esc(field.key)}">
      ${rowInfoHtml({ label, desc: t(desc), help: field.help ? t(field.help) : undefined, forId: id })}
      <div class="${cellClass}">
        <button type="button" class="btn sm icon-only ghost revert-btn"
          data-revert-kind="option" data-revert-key="${esc(field.key)}"
          title="${tx('Reset {0}', label)}" aria-label="${tx('Reset {0}', label)}"${dim.disabled ? ' disabled' : ''}>${icons.revert}</button>
        ${controlHtml}
      </div>
    </div>`
}

/** Where the game keeps its saves: `<data folder>\7952987A\saves`. */
function saveFolderPath(): string {
  const data = config.paths.dataDir.replace(/[\\/]+$/, '')
  return data ? `${data}\\7952987A\\saves` : ''
}

/** Settings' one-line Save folder row, below the data folder. */
function renderSaveFolderRow(): string {
  const path = saveFolderPath()
  const off = path ? '' : ' disabled'
  return `
    <div class="setting-row save-folder-row" data-row-key="saves:folder">
      <div class="setting-info">
        <div class="setting-label-row">
          <span class="setting-label">${tx('Save folder')}</span>
          <span class="save-folder-path" title="${esc(path)}">${esc(path || t('Not set'))}</span>
        </div>
      </div>
      <div class="setting-control-cell save-buttons">
        <button type="button" class="btn sm ghost" data-action="saves-copy-path"${off}>${icons.copy}<span>${tx('Copy')}</span></button>
        <button type="button" class="btn sm" data-action="saves-open" title="${tx('Open the save folder')}"${off}>${icons.folder}<span>${tx('Open')}</span></button>
      </div>
    </div>`
}

/** Opens the photo mode folder in Explorer (made first when there are no photos yet). */
async function openScreenshotFolder(): Promise<void> {
  if (!config.paths.dataDir) return
  try {
    await invoke<void>('open_screenshots', { dataDir: config.paths.dataDir })
  } catch (error) {
    setNotice(error, true)
  }
}

/** Opens the save folder in Explorer (made first when there are no saves yet). */
async function openSaveFolder(): Promise<void> {
  if (!config.paths.dataDir) return
  try {
    await invoke<void>('open_saves', { dataDir: config.paths.dataDir })
  } catch (error) {
    setNotice(error, true)
  }
}

function renderPathSettingRow(key: keyof Paths): string {
  const field = pathFields.find(f => f.key === key)!
  const val = config.paths[key]
  const st = pathStates[key]
  const dotCls = st.state === 'ok' ? 'ok' : st.state === 'optional' ? 'hollow' : 'warn'
  const stateCls = st.state === 'ok' ? 'ok' : st.state === 'optional' ? '' : 'warn'
  const clearBtn =
    field.optional && val
      ? `<button type="button" class="btn sm icon-only ghost" data-clear-path="${field.key}" title="${tx('Clear {0}', t(field.label))}" aria-label="${tx('Clear {0}', t(field.label))}">${icons.close}</button>`
      : ''

  return `
    <div class="setting-row is-path-row" data-path-row="${field.key}" data-row-key="path:${field.key}">
      <div class="setting-path-head">
        <div class="setting-info">
          <div class="setting-label-row">
            <span class="dot ${dotCls}" id="path-dot-${field.key}"></span>
            <label class="setting-label" for="path-${field.key}">${tx(field.label)}</label>
            <span class="path-state-inline ${stateCls}" id="path-state-${field.key}">${esc(backendText(st.detail))}</span>
          </div>
          <p class="setting-desc">${tx(field.help)}</p>
        </div>
      </div>
      <div class="path-input-group">
        <input class="input" id="path-${field.key}" data-path="${field.key}" spellcheck="false"
          value="${esc(val)}" placeholder="${tx(field.help)}" title="${esc(val)}">
        ${clearBtn}
        <button type="button" class="btn sm" data-pick="${field.key}">${icons.folder}<span>${tx('Browse')}</span></button>
      </div>
    </div>`
}

function renderFieldByKey(key: string): string {
  // Weather variety only matters for Varied weather.
  if (key === 'weatherVariance' && config.launch.weather !== 'varied') return ''
  // The tone mapper only matters with HDR output on.
  if (key === 'hdr_tonemap' && settingValue('hdr') !== 'on') return ''
  // TrueKeys: with keyboard & mouse, and always while on or found, so it can be turned off.
  if (key === 'trueKeys' && config.launch.input !== 'keyboard' && !config.launch.trueKeys && truekeysState !== 'installed') return ''
  const def = definitions.get(key)
  if (def) return renderTitleSettingRow(def)
  const lf = launchFields.find(f => f.key === key)
  if (lf) return renderLaunchFieldRow(lf)
  return ''
}

function renderUpscalingCallout(): string {
  const nvidia = isNvidiaGpu()
  const stack = dlssFgStackState()

  if (!nvidia) {
    return `
      <div class="callout" role="note">
        <div class="callout-body">
          <span class="callout-icon">${icons.info}</span>
          <p class="callout-text">
            ${t('Try FSR Quality with 2× frame generation on AMD or Intel.')}
          </p>
        </div>
        <div class="callout-actions">
          <button type="button" class="btn sm primary" data-action="apply-best-preset">${tx('Apply FSR 2× Setup')}</button>
        </div>
      </div>`
  }

  const needsInstall = stack.checked && (!stack.streamlineReady || !stack.mfgReady)
  return `
    <div class="callout" role="note">
      <div class="callout-body">
        <span class="callout-icon">${icons.spark}</span>
        <p class="callout-text">
          ${t('Use DLSS frame generation for smoother motion on RTX cards.')}
        </p>
      </div>
      <div class="callout-actions">
        ${
          needsInstall
            ? `<button type="button" class="btn sm primary" data-action="install-dlss-fg">${icons.download}<span>${tx('Install DLSS FG + MFG')}</span></button>`
            : ''
        }
        <button type="button" class="btn sm ${needsInstall ? '' : 'primary'}" data-action="apply-best-preset">${tx('Apply RTX preset')}</button>
      </div>
    </div>`
}

function renderDlssRuntimeCallouts(): string {
  if (!runtimesChecked) return ''
  const dlssAvailable = !getFieldDimState('dlssInt8').disabled
  const fg = settingValue('frame_generation')
  const fgActive = fg !== 'default' && fg !== 'off'
  const wantsXess = settingValue('upscaler') === 'xess' || (fgActive && settingValue('frame_generator') === 'xess')
  const features = [
    { enabled: wantsXess, id: 'xess', label: 'Intel XeSS 3.0.2' },
    { enabled: dlssAvailable && settingValue('ray_reconstruction') === 'on', id: 'dlss-rr', label: t('DLSS Ray Reconstruction') },
    { enabled: dlssAvailable && config.launch.dlssInt8 !== 'off', id: 'dlss-int8', label: t('DLSS INT8 Accelerator') },
  ]
  const unavailable = !config.paths.beerExe
  const disabled = unavailable || runtimeBusy || isBusyProcess() || updateInstalling
  return features
    .filter(({ enabled, id }) => enabled && packages.some(pkg => pkg.id === id && pkg.status === 'Missing'))
    .map(({ id, label }) => `
      <div class="callout" role="note">
        <div class="callout-body">
          <span class="callout-icon">${icons.info}</span>
          <p class="callout-text">${tx('Install {0} to use this option.', label)}</p>
        </div>
        <div class="callout-actions">
          <button type="button" class="btn sm primary" data-runtime="${esc(id)}" data-unavailable="${unavailable}"${disabled ? ' disabled' : ''}>
            ${icons.download}<span>${tx('Install {0}', label)}</span>
          </button>
        </div>
      </div>`)
    .join('')
}

function formatKeyLabel(token: string): string {
  const map: Record<string, string> = {
    Mouse1: t('LMB'),
    Mouse2: t('RMB'),
    Mouse3: t('MMB'),
    Mouse4: t('MB4'),
    Mouse5: t('MB5'),
    WheelUp: t('Wheel ↑'),
    WheelDown: t('Wheel ↓'),
    CapsLock: 'Caps',
    Backspace: 'Bksp',
    Left: '←',
    Up: '↑',
    Right: '→',
    Down: '↓',
  }
  if (map[token]) return map[token]
  if (/^0x[0-9a-f]{2}$/i.test(token)) {
    const code = Number.parseInt(token.slice(2), 16)
    if (code >= 0x70 && code <= 0x7b) return `F${code - 0x6f}`
    if (code >= 0x60 && code <= 0x69) return `Num${code - 0x60}`
    const vkNames: Record<number, string> = {
      0x14: 'Caps',
      0x21: 'PgUp',
      0x22: 'PgDn',
      0x23: 'End',
      0x24: 'Home',
      0x2d: 'Ins',
      0x2e: 'Del',
      0xa0: 'LShift',
      0xa1: 'RShift',
      0xa2: 'LCtrl',
      0xa3: 'RCtrl',
      0xa4: 'LAlt',
      0xa5: 'RAlt',
      0xba: ';',
      0xbb: '=',
      0xbc: ',',
      0xbd: '-',
      0xbe: '.',
      0xbf: '/',
      0xc0: '`',
      0xdb: '[',
      0xdc: '\\',
      0xdd: ']',
      0xde: "'",
    }
    if (vkNames[code]) return vkNames[code]
  }
  return token
}

function domKeyToToken(event: KeyboardEvent): string | null {
  const { code, key } = event
  if (/^Key([A-Z])$/.test(code)) return code.slice(3)
  if (/^Digit([0-9])$/.test(code)) return code.slice(5)
  if (key.length === 1 && /^[a-z0-9]$/i.test(key)) return key.toUpperCase()
  const named: Record<string, string> = {
    Backspace: 'Backspace',
    Tab: 'Tab',
    Enter: 'Enter',
    NumpadEnter: 'Enter',
    ShiftLeft: 'Shift',
    ShiftRight: 'Shift',
    ControlLeft: 'Ctrl',
    ControlRight: 'Ctrl',
    AltLeft: 'Alt',
    AltRight: 'Alt',
    CapsLock: 'CapsLock',
    Space: 'Space',
    ArrowLeft: 'Left',
    ArrowUp: 'Up',
    ArrowRight: 'Right',
    ArrowDown: 'Down',
  }
  if (named[code]) return named[code]
  if (/^F([1-9]|1[0-2])$/.test(code)) {
    return code
  }
  if (/^Numpad([0-9])$/.test(code)) {
    return 'Num' + code.slice(6)
  }
  const extraVk: Record<string, number> = {
    CapsLock: 0x14,
    PageUp: 0x21,
    PageDown: 0x22,
    End: 0x23,
    Home: 0x24,
    Insert: 0x2d,
    Delete: 0x2e,
    Semicolon: 0xba,
    Equal: 0xbb,
    Comma: 0xbc,
    Minus: 0xbd,
    Period: 0xbe,
    Slash: 0xbf,
    Backquote: 0xc0,
    BracketLeft: 0xdb,
    Backslash: 0xdc,
    BracketRight: 0xdd,
    Quote: 0xde,
  }
  if (extraVk[code] != null) {
    return '0x' + extraVk[code].toString(16).toUpperCase().padStart(2, '0')
  }
  return null
}

function mouseButtonToToken(button: number): string | null {
  switch (button) {
    case 0:
      return 'Mouse1'
    case 2:
      return 'Mouse2'
    case 1:
      return 'Mouse3'
    case 3:
      return 'Mouse4'
    case 4:
      return 'Mouse5'
    default:
      return null
  }
}

function bindingPaths() {
  const { bindings, gameDir, dataDir } = config.paths
  return { bindingsPath: bindings, gameDir, dataDir }
}

function applyBindings(payload: BindingsPayload): void {
  bindingsState = payload.bindings ?? undefined
  bindingsSource = payload.source
  bindingsError = payload.error ?? undefined
}

async function refreshBindings(notify = false): Promise<void> {
  if (bindingsSaveTimer !== undefined) void persistBindings()
  const pending = bindingsRevision
  await bindingsQueue
  if (pending !== bindingsRevision) return
  const revision = ++bindingsRevision
  bindingsLoading = true
  bindingsError = undefined
  try {
    const payload = await invoke<BindingsPayload>('load_bindings', bindingPaths())
    if (revision !== bindingsRevision) return
    applyBindings(payload)
    if (notify) {
      if (payload.error) setNotice(payload.error, true)
      else setNotice(t('Reloaded bindings.ini from disk.'))
    }
  } catch (error) {
    if (revision !== bindingsRevision) return
    bindingsState = undefined
    bindingsSource = undefined
    bindingsError = error instanceof Error ? error.message : String(error)
    if (notify) setNotice(error, true)
  } finally {
    if (revision === bindingsRevision) {
      bindingsLoading = false
      if (tab === 'Controls' || tab === 'Game') drawPageContent()
    }
  }
}

// Both saves and resets replace the whole file. Run snapshots in order and
// drop stale replies so an older edit cannot win on disk or on screen.
function persistBindings(label = t('Saved'), reset = false): Promise<void> {
  window.clearTimeout(bindingsSaveTimer)
  bindingsSaveTimer = undefined
  if (!bindingsSource || (!bindingsState && !reset)) return bindingsQueue
  // Queued edits from one load share the last written revision; a reload
  // starts a new chain and cannot retarget an older edit.
  const expected = bindingsSource
  const revision = ++bindingsRevision
  const paths = bindingPaths()
  const snapshot = reset ? undefined : structuredClone(bindingsState)
  bindingsLoading = reset
  if (reset) {
    // A second edit must start from the restored defaults, never the old map.
    bindingsState = undefined
    capturingBind = null
    drawPageContent()
  }
  savingCount++
  updateSyncPill()
  bindingsQueue = bindingsQueue.then(async () => {
    const payload = reset
      ? await invoke<BindingsPayload>('reset_bindings', { ...paths, expected })
      : await invoke<BindingsPayload>('save_bindings', { ...paths, expected, bindings: snapshot })
    Object.assign(expected, payload.source)
    if (revision !== bindingsRevision) return
    applyBindings(payload)
    // A first save may have gone to the data folder. Update the label without
    // redrawing the controls while the player is editing.
    const path = el('kb-toolbar-path')
    if (path) path.title = path.textContent = payload.source.path
    if (config.paths.bindings !== payload.source.path) {
      config.paths.bindings = payload.source.path
      await invoke<void>('save_config', { config })
    }
    if (revision === bindingsRevision) flashSaved(label)
  }).catch(error => {
    if (revision !== bindingsRevision) return
    if (error === 'bindings-changed') {
      bindingsState = undefined
      bindingsSource = undefined
      capturingBind = null
      bindingsError = t('Bindings changed on disk. Your edit was not saved. Reload and try again.')
      setNotice(bindingsError, true)
      if (!reset && tab === 'Controls') drawPageContent()
      return
    }
    bindingsError = error instanceof Error ? error.message : String(error)
    setNotice(error, true)
  }).finally(() => {
    savingCount = Math.max(0, savingCount - 1)
    updateSyncPill()
    if (reset && revision === bindingsRevision) {
      bindingsLoading = false
      if (tab === 'Controls') drawPageContent()
    }
  })
  return bindingsQueue
}

function scheduleBindingsSave(label = t('Saved'), delay = 180): void {
  bindingsRevision++
  bindingsLoading = false
  window.clearTimeout(bindingsSaveTimer)
  bindingsSaveTimer = window.setTimeout(() => {
    void persistBindings(label)
  }, delay)
}

function commitCapturedKey(token: string): void {
  if (!capturingBind || !bindingsState) return
  const { action, index } = capturingBind
  capturingBind = null
  const current = [...(bindingsState.keys[action] ?? [])]
  const existingIdx = current.findIndex(k => k.toLowerCase() === token.toLowerCase())
  if (index === null) {
    if (existingIdx === -1) current.push(token)
  } else {
    if (existingIdx !== -1 && existingIdx !== index) {
      current.splice(existingIdx, 1)
    }
    const targetIdx = Math.min(index, current.length)
    if (targetIdx < current.length) current[targetIdx] = token
    else current.push(token)
  }
  bindingsState.keys[action] = current
  drawPageContent()
  void persistBindings(t('Keybind saved'))
}

/* ============================================================================
 * Pages: every page but Home is its sections of rows (controls.ts `sections`)
 * ============================================================================ */

/** The launcher's own rows: their name and line from `customRows`. */
function customRowHtml(
  key: string,
  control: string,
  opts: { modified?: boolean; desc?: string; help?: string; forId?: string; cellClass?: string; dimmed?: boolean } = {},
): string {
  const row = CUSTOM_ROWS.get(key)
  const label = t(row?.label ?? key)
  return `
    <div class="setting-row${opts.modified ? ' is-modified' : ''}${opts.dimmed ? ' is-dimmed' : ''}" data-row-key="${esc(key)}">
      ${rowInfoHtml({ label, desc: opts.desc ?? t(row?.description ?? ''), help: opts.help, forId: opts.forId, dot: opts.modified !== undefined })}
      <div class="setting-control-cell${opts.cellClass ? ' ' + opts.cellClass : ''}">${control}</div>
    </div>`
}

function revertButton(kind: string, key: string, label: string): string {
  return `<button type="button" class="btn sm icon-only ghost revert-btn" data-revert-kind="${kind}" data-revert-key="${esc(key)}"
    title="${tx('Reset {0}', label)}" aria-label="${tx('Reset {0}', label)}">${icons.revert}</button>`
}

/** The Linux launcher's own rows: the runner, shown on Linux only. */
function onLinux(): boolean {
  return boot?.platform === 'linux'
}

type LinuxPathKey = 'proton' | 'wine' | 'prefix'

function linuxRunner(): LinuxRunner {
  config.linux ??= { runner: '', proton: '', wine: '', prefix: '' }
  return config.linux
}

function renderLinuxRow(key: string): string {
  if (!onLinux()) return ''
  const runner = linuxRunner()
  if (key === 'linux:runner') {
    const current = runner.runner === 'wine' ? 'wine' : 'proton'
    // Proton and Wine are names: not translated.
    return customRowHtml(key, `
      <div class="select-wrap">
        <select id="linux-runner" class="select-native" data-linux-runner="1">
          ${[['proton', 'Proton'], ['wine', 'Wine']].map(([value, label]) => `<option value="${value}"${current === value ? ' selected' : ''}>${label}</option>`).join('')}
        </select>
        <span class="select-chevron">${icons.chevron}</span>
      </div>`, { forId: 'linux-runner', cellClass: 'wide' })
  }
  const field = key.slice('linux:'.length) as LinuxPathKey
  const row = CUSTOM_ROWS.get(key)
  const value = runner[field]
  return `
    <div class="setting-row is-path-row" data-row-key="${esc(key)}">
      <div class="setting-path-head">
        ${rowInfoHtml({ label: t(row?.label ?? key), desc: t(row?.description ?? ''), forId: 'linux-' + field, dot: false })}
      </div>
      <div class="path-input-group">
        <input class="input" id="linux-${field}" data-linux-path="${field}" spellcheck="false"
          value="${esc(value)}" placeholder="${tx('Auto')}" title="${esc(value)}">
        <button type="button" class="btn sm" data-action="linux-pick" data-linux-key="${field}">${icons.folder}<span>${tx('Browse')}</span></button>
      </div>
    </div>`
}

/** Saves a Linux runner choice, and checks the runner again. */
async function changeLinuxRunner(change: Partial<LinuxRunner>, label: string): Promise<void> {
  Object.assign(linuxRunner(), change)
  await saveConfig(label)
  drawPageContent()
  void refreshSetup()
}

async function pickLinuxPath(field: LinuxPathKey): Promise<void> {
  const label = CUSTOM_ROWS.get('linux:' + field)?.label ?? field
  const chosen = await open({
    title: t('Select {0}', t(label)),
    directory: field !== 'wine',
    multiple: false,
    defaultPath: linuxRunner()[field] || undefined,
  })
  if (typeof chosen !== 'string') return
  const change: Partial<LinuxRunner> = {}
  change[field] = chosen
  await changeLinuxRunner(change, label)
}

function renderLauncherRow(key: string): string {
  switch (key) {
    case 'launcher:language': {
      const current = config.language
      return customRowHtml(key, `
        <div class="select-wrap">
          <select id="launcher-language" class="select-native" data-launcher-language="1">
            ${LAUNCHER_LANGUAGES.map(([code, label]) => `<option value="${esc(code)}"${current === code ? ' selected' : ''}>${esc(code === 'auto' ? t(label) : label)}</option>`).join('')}
          </select>
          <span class="select-chevron">${icons.chevron}</span>
        </div>`, { forId: 'launcher-language', cellClass: 'wide' })
    }
    case 'launcher:uiScale':
      return customRowHtml(key, renderUiScaleControl())
    case 'launcher:theme': {
      const active = detectActivePreset(config.theme)
      const custom = hasCustomTokenOverrides(config.theme)
      const options = PALETTE_PRESETS.map(p => `<option value="${p.id}"${p.id === active && !custom ? ' selected' : ''}>${tx(p.name)}</option>`).join('')
      return customRowHtml(key, `
        <div class="select-wrap">
          <select id="launcher-theme" class="select-native" data-theme-preset="1">
            ${custom ? `<option value="" selected disabled>${esc(t('{0} (Custom)', t(getPreset(active).name)))}</option>` : ''}${options}
          </select>
          <span class="select-chevron">${icons.chevron}</span>
        </div>`, { forId: 'launcher-theme', cellClass: 'wide' })
    }
    case 'launcher:palette': {
      const active = detectActivePreset(config.theme)
      const custom = hasCustomTokenOverrides(config.theme)
      const resolved = resolveEffectiveTokens(config.theme)
      return customRowHtml(key, `
        <button type="button" class="palette-trigger" id="palette-trigger"
          data-action="open-palette" aria-haspopup="dialog" aria-expanded="${paletteOpen}" aria-controls="palette-drawer">
          <span class="swatch-trio" id="palette-trigger-swatches" aria-hidden="true">
            ${[resolved.bg, resolved.surface, resolved.accent].map(c => `<span class="swatch-dot" style="background:${c}"></span>`).join('')}
          </span>
          <span id="palette-trigger-name">${esc(custom ? t('{0} (Custom)', t(getPreset(active).name)) : t(getPreset(active).name))}</span>
        </button>`)
    }
    case 'launcher:shortcut':
      return customRowHtml(key, `<span class="save-buttons">
          <button type="button" class="btn sm ${shortcutOnDesktop ? 'ghost' : 'primary'}" data-action="shortcut-add"${shortcutBusy ? ' disabled' : ''}>${icons.mug}<span>${shortcutOnDesktop ? tx('Update shortcut') : tx('Add shortcut')}</span></button>
          <button type="button" class="btn sm ghost" data-action="shortcut-icon"${shortcutBusy ? ' disabled' : ''}>${tx('Custom icon…')}</button>
        </span>`, { desc: shortcutOnDesktop ? t('Beer is on your desktop.') : undefined })
    case 'help:saveLogs':
      return customRowHtml(key, `<button type="button" class="btn sm" data-action="save-logs">${icons.download}<span>${tx('Save logs')}</span></button>`)
    case 'help:licenses':
      return customRowHtml(key, `<button type="button" class="btn sm" data-action="open-licenses">${icons.folder}<span>${tx('Open licenses folder')}</span></button>`,
        { desc: `v${boot?.appVersion ?? ''}` })
    case 'nvprofile': {
      // The driver profile is the Windows driver's.
      if (onLinux()) return ''
      // Its real state, from the check Home's step uses (`nvheap_status`).
      const state = nvheap?.status === 'ok'
        ? `${t('On')} · ${t('Raised for beer.exe.')}`
        : nvheap?.status === 'info'
          ? t('Could not be checked.')
          : nvheap
            ? `${t('Off')} · ${t('Gives the driver more shader memory, so the game is not reset with device-removed errors. Asks for administrator approval once.')}`
            : nvheap === null
              ? t('Changes NVIDIA driver settings. May ask for administrator approval.')
              : t('Checking…')
      return customRowHtml(key, `<button type="button" class="btn sm" data-process="profile">${icons.spark}<span>${tx('Apply NV Profile')}</span></button>`, { desc: state })
    }
  }
  return ''
}

/** Game's saves: Import, Export, the folder, and saves from another install. */
function renderSavesRow(key: string): string {
  if (key === 'saves:backup') {
    return customRowHtml(key, saveButtons(), { desc: savesSummaryText(), help: t(CUSTOM_ROWS.get(key)!.description) })
  }
  if (key === 'saves:folder') return renderSaveFolderRow()
  if (key === 'saves:restore') return renderSaveBackupsRow(key)
  if (key === 'versions:switch') return renderVersionsRow(key)
  if (key === 'saves:screenshots') {
    const off = config.paths.dataDir ? '' : ' disabled'
    return customRowHtml(key, `<button type="button" class="btn sm" data-action="screenshots-open"${off}>${icons.folder}<span>${tx('Open')}</span></button>`,
      { help: t(CUSTOM_ROWS.get(key)!.description) })
  }
  if (!config.paths.dataDir) return ''
  const list = saveSources ?? []
  const desc = saveSources === null
    ? t('Looking for saves from other installs…')
    : list.length
      ? undefined
      : t('No saves found automatically. Pick the folder of your other install (the one with its data folder).')
  const head = customRowHtml(key, `<button type="button" class="btn sm" data-action="saves-browse">${icons.folder}<span>${tx('Pick folder')}</span></button>`,
    { desc, help: t(CUSTOM_ROWS.get(key)!.description) })
  const sources = list.map(src => {
    const when = src.newest ? new Date(src.newest * 1000).toLocaleString(getLanguage()) : t('unknown date')
    const result = setupResults['saves:' + src.dataDir]
    return `
      <div class="setting-row save-source-row">
        ${rowInfoHtml({ label: `${t(src.label)} · ${t('Saves: {0}', src.slots)}`, desc: result ? backendText(result) : t('{0} · newest {1}', src.dataDir, when), dot: false })}
        <div class="setting-control-cell">
          <button type="button" class="btn sm primary" data-action="saves-import" data-source="${esc(src.dataDir)}"${setupBusy ? ' disabled' : ''}>${icons.download}<span>${tx('Import saves')}</span></button>
        </div>
      </div>`
  })
  return head + sources.join('')
}

/** The game's raw settings.ini fields, in their groups, behind one disclosure. */
function renderRawSettings(): string {
  const advancedDefs = [...definitions.values()].filter(def => def.advanced)
  const groupsHtml = advancedGroups
    .map(group => {
      const defs = advancedDefs.filter(def => advancedGroup(def) === group)
      if (!defs.length) return ''
      return `<div class="adv-group-title">${tx(group)} · ${defs.length}</div>
        <div class="flat-rows inset">${defs.map(renderTitleSettingRow).join('')}</div>`
    })
    .join('')
  const row = CUSTOM_ROWS.get('raw')!
  return `
    <div class="callout warn-callout" role="note">
      <div class="callout-body">
        <span class="callout-icon">${icons.info}</span>
        <p class="callout-text">${tx(row.description)}</p>
      </div>
      <div class="callout-actions">
        <button type="button" class="btn sm ghost" data-action="reload-settings" title="${tx('Reload settings.ini from disk')}">${icons.refresh}<span>${tx('Reload INI')}</span></button>
      </div>
    </div>
    <details class="card adv-disclosure" id="advanced-disclosure" data-row-key="raw"${rawOpen ? ' open' : ''}>
      <summary>
        <span class="card-head-left">
          <span class="card-title">${tx('Experimental graphics')}</span>
          <span class="card-subtitle">${tx('{0} raw engine settings · host effect untested', advancedDefs.length)}</span>
        </span>
        <span class="chevron">${icons.chevron}</span>
      </summary>
      ${groupsHtml}
    </details>`
}

/* ---------------------------------------------------------------------------
 * Controls: bindings.ini rows and key bindings
 * ------------------------------------------------------------------------ */

type BindingKey = keyof typeof bindingDefaults

const ALL_ACTIONS = keybindGroups.flatMap(group => group.actions)

/** Whether a key row or bindings.ini row belongs to the key style in use. */
function rowInStyle(id: string): boolean {
  const style = bindingsState?.keyStyle ?? 'smart'
  if (id.startsWith('key:')) {
    const own = ALL_ACTIONS.find(action => action.key === id.slice(4))?.style ?? 'smart'
    return own === 'both' || own === style
  }
  return !(style === 'simple' && id.startsWith('kb:') && smartOnlyBindings.has(id.slice(3)))
}

function bindingModified(key: BindingKey): boolean {
  const b = bindingsState
  if (!b) return false
  const value = b[key]
  const fallback = bindingDefaults[key]
  return typeof value === 'number' ? Math.abs(value - (fallback as number)) > 1e-9 : value !== fallback
}

function bindingsPlaceholder(): string {
  if (bindingsLoading && !bindingsState) return `<div class="empty-state">${tx('Loading bindings.ini…')}</div>`
  return `<div class="empty-state">${esc(bindingsError ? backendText(bindingsError) : t('Could not load bindings.ini.'))}
      <div style="margin-top:10px"><button type="button" class="btn sm" data-action="reload-bindings">${icons.refresh}<span>${tx('Retry')}</span></button></div>
    </div>`
}

function bindingSegmented(attr: string, label: string, options: SegmentedOption[], current: string, disabled = false): string {
  return `<div class="segmented" role="radiogroup" aria-label="${esc(label)}">${options
    .map(opt => `<button type="button" class="seg-btn" data-${attr}="${esc(opt.value)}" aria-pressed="${current === opt.value}"${disabled ? ' disabled' : ''}>${tx(opt.label)}</button>`)
    .join('')}</div>`
}

function renderBindingRow(key: string): string {
  const b = bindingsState
  if (!b || !(key in bindingDefaults) || !rowInStyle('kb:' + key)) return ''
  const name = key as BindingKey
  const row = CUSTOM_ROWS.get('kb:' + key)!
  const label = t(row.label)
  const modified = bindingModified(name)
  let control = ''
  let dimmed = false
  let desc: string | undefined
  switch (key) {
    case 'aimSensitivity':
    case 'sensitivity': {
      const [min, max, step, numMin, numMax, numStep] = key === 'aimSensitivity'
        ? [0.0001, 0.01, 0.0001, 0.00005, 0.05, 0.0001]
        : [0.01, 0.5, 0.005, 0.005, 5, 0.005]
      const value = b[key]
      const pct = Math.max(0, Math.min(100, ((value - min) / (max - min)) * 100))
      control = `
        <div class="kb-sens-control">
          <input type="range" class="range" data-kb-range="${key}" min="${min}" max="${max}" step="${step}"
            value="${Math.min(max, Math.max(min, value))}" style="--fill:${pct}%" aria-label="${esc(label)}">
          <input type="number" class="input num" data-kb-num="${key}" min="${numMin}" max="${numMax}" step="${numStep}" value="${value}" aria-label="${esc(label)}">
        </div>`
      break
    }
    case 'prompts':
      // The launcher's Input sets the prompts itself unless it is Automatic.
      dimmed = !!config.launch.input && config.launch.input !== 'auto'
      if (dimmed) desc = t('Used when Input is Automatic.')
      control = bindingSegmented('kb-prompts', label, promptStyleOptions, b.prompts, dimmed)
      break
    case 'keyStyle':
      control = bindingSegmented('kb-keystyle', label, keyStyleOptions, b.keyStyle)
      break
    case 'vehicleAutoCenter':
      control = bindingSegmented('kb-autocenter', label, autoCenterOptions, b.vehicleAutoCenter)
      break
    case 'sprintMode':
      control = bindingSegmented('kb-sprint', label, sprintModeOptions, b.sprintMode)
      break
    default:
      control = `
        <label class="switch">
          <input type="checkbox" data-kb-bool="${key}"${b[name] ? ' checked' : ''} aria-label="${esc(label)}">
          <span class="switch-track"></span>
        </label>`
  }
  return `
    <div class="setting-row${modified ? ' is-modified' : ''}${dimmed ? ' is-dimmed' : ''}" data-row-key="kb:${key}">
      ${rowInfoHtml({ label, desc: desc ?? t(row.description), help: desc ? t(row.description) : undefined })}
      <div class="setting-control-cell">${revertButton('kb', key, label)}${control}</div>
    </div>`
}

function renderBindingsFileRow(): string {
  if (!bindingsState) return `<div class="setting-row" data-row-key="kb:file">${bindingsPlaceholder()}</div>`
  const path = bindingsSource?.path || 'bindings.ini'
  return customRowHtml('kb:file', `
      <button type="button" class="btn sm ghost" data-action="reload-bindings" title="${tx('Reload bindings.ini from disk')}">${icons.refresh}<span>${tx('Reload')}</span></button>`,
    { desc: path + (bindingsSource?.digest ? '' : t(' (will be created on edit)')), help: t(CUSTOM_ROWS.get('kb:file')!.description) })
}

/** The other everywhere actions that `token` is also bound to, by label. Every
 *  Simple row is read everywhere; the two styles' rows never meet. */
function keyConflicts(keys: Record<string, string[]>, action: string, token: string): string[] {
  const simple = ALL_ACTIONS.find(item => item.key === action)?.style === 'simple'
  const everywhere = (key: string, style?: string): boolean => (simple ? style === 'simple' : everywhereActions.has(key))
  if (!everywhere(action, simple ? 'simple' : undefined)) return []
  const want = token.toLowerCase()
  return ALL_ACTIONS
    .filter(other => other.key !== action && everywhere(other.key, other.style))
    .filter(other => (keys[other.key] ?? []).some(k => k.toLowerCase() === want))
    .map(other => t(other.label))
}

function captureBoxHtml(): string {
  return `<span class="kb-capture-box">
      <span class="kb-capture-prompt">${tx('Press key / mouse…')}</span>
      <button type="button" class="btn sm ghost" data-kb-bind-esc="1" title="${tx('Bind Escape key')}">Esc</button>
      <button type="button" class="btn sm ghost" data-kb-cancel="1">${tx('Cancel')}</button>
    </span>`
}

function keysModified(action: string): boolean {
  const bound = bindingsState?.keys[action] ?? []
  const fallback = defaultKeys[action] ?? []
  return bound.length !== fallback.length || bound.some((k, i) => k.toLowerCase() !== fallback[i].toLowerCase())
}

function renderKeyRow(actionKey: string): string {
  const b = bindingsState
  const action = ALL_ACTIONS.find(item => item.key === actionKey)
  if (!b || !action || !rowInStyle('key:' + actionKey)) return ''
  const bound = b.keys[action.key] ?? []
  const isCapturingHere = capturingBind?.action === action.key
  const label = t(action.label)
  const pillsHtml = bound
    .map((token, idx) => {
      if (isCapturingHere && capturingBind?.index === idx) return captureBoxHtml()
      const clash = keyConflicts(b.keys, action.key, token)
      const tip = clash.length ? t('Also bound to {0}: one press does both.', clash.join(', ')) : t('Click to rebind ({0})', token)
      return `<span class="kb-pill${clash.length ? ' is-conflict' : ''}">
        <button type="button" class="kb-pill-key" data-kb-capture="${esc(action.key)}" data-kb-index="${idx}" title="${esc(tip)}">${clash.length ? icons.info : ''}${esc(formatKeyLabel(token))}</button>
        <button type="button" class="kb-pill-remove" data-kb-remove="${esc(action.key)}" data-kb-index="${idx}" aria-label="${tx('Remove {0} from {1}', token, label)}">${icons.close}</button>
      </span>`
    })
    .join('')
  const addCaptureHtml =
    isCapturingHere && capturingBind?.index === null
      ? captureBoxHtml()
      : bound.length && oneKeyActions.has(action.key)
        ? ''
        : `<button type="button" class="kb-add-btn" data-kb-capture="${esc(action.key)}">${bound.length ? t('+ Add') : t('+ Bind')}</button>`
  return `
    <div class="setting-row${keysModified(action.key) ? ' is-modified' : ''}" data-row-key="key:${esc(action.key)}">
      ${rowInfoHtml({ label, desc: t(action.description), extra: `<span class="kb-pad-tag">${tx(action.pad)}</span>` })}
      <div class="setting-control-cell">
        ${revertButton('key', action.key, label)}
        <div class="kb-pills">${pillsHtml}${addCaptureHtml}</div>
      </div>
    </div>`
}

/* ---------------------------------------------------------------------------
 * Sections and pages
 * ------------------------------------------------------------------------ */

function renderRowById(id: string): string {
  if (id.startsWith('path:')) return renderPathSettingRow(id.slice(5) as keyof Paths)
  if (id.startsWith('key:')) return renderKeyRow(id.slice(4))
  if (id === 'kb:file') return renderBindingsFileRow()
  if (id.startsWith('kb:')) return renderBindingRow(id.slice(3))
  if (id.startsWith('trainer:')) return renderTrainerKeyRow(id)
  if (id.startsWith('saves:')) return renderSavesRow(id)
  if (id.startsWith('linux:')) return renderLinuxRow(id)
  if (id.startsWith('launcher:') || id.startsWith('help:') || id === 'nvprofile') return renderLauncherRow(id)
  switch (id) {
    case 'raw':
      return renderRawSettings()
    case 'fix:pc':
      return renderSetup()
    case 'fix:downloads':
      return renderRuntimes()
    case 'log':
      return renderConsole()
  }
  return renderFieldByKey(id)
}

/** What a section shows above its rows. */
function sectionIntro(section: SectionMeta): string {
  if (section.id === 'quality') return renderUpscalingCallout() + renderDlssRuntimeCallouts()
  if (section.id === 'mouse' && !bindingsState) return bindingsPlaceholder()
  if (section.id === 'trainer' && config.launch.trainer) {
    return `
      <div class="callout">
        <div class="callout-body">
          <span class="callout-icon">${icons.info}</span>
          <span class="callout-text">${tx('The launcher keeps these keys but cannot change them in the menu yet. Change them in the game with F4 for now.')}</span>
        </div>
      </div>`
  }
  if (section.id === 'keys' && bindingsState) {
    const line = bindingsState.keyStyle === 'simple'
      ? t('Simple keys: each key presses one pad button, so any controller scheme in the game’s settings works.')
      : t('Smart keys match the game’s Classic controller scheme. Using another scheme? Set Key style to Simple.')
    return `
      <div class="callout">
        <div class="callout-body">
          <span class="callout-icon">${icons.info}</span>
          <span class="callout-text">${line}</span>
        </div>
      </div>`
  }
  return ''
}

/** A key group's one-line summary: its first keys, or the minigame hint. */
function groupSubtitle(section: SectionMeta): string {
  if (section.id === 'keys-' + (keybindGroups.length - 1)) {
    return t('Hold Alt + mouse or use I/J/K/L for 360° minigames (hotwiring, lockpicking, fishing)')
  }
  const keys = section.rows.flatMap(row => (bindingsState?.keys[row.slice(4)] ?? []).slice(0, 1)).map(formatKeyLabel)
  return keys.join(' · ')
}

const WHOLE_SECTIONS = new Set(['fix:pc', 'fix:downloads', 'log', 'raw'])

function renderSectionHtml(section: SectionMeta): string {
  const only = section.rows.length === 1 ? section.rows[0] : ''
  if (WHOLE_SECTIONS.has(only)) {
    const title = only === 'raw' ? `<h3 class="adv-section-title">${tx(section.title)}</h3>` : ''
    return `<section class="page-section" id="sec-${section.id}"${only === 'raw' ? '' : ` data-row-key="${esc(only)}"`}>${title}${renderRowById(only)}</section>`
  }
  const rows = section.rows.map(renderRowById).join('')
  const intro = sectionIntro(section)
  if (section.collapsible) {
    if (!rows) return ''
    return `
      <details class="card adv-disclosure kb-group" id="sec-${section.id}" data-group="${section.id}"${openGroups.has(section.id) ? ' open' : ''}>
        <summary>
          <span class="card-head-left">
            <span class="card-title">${tx(section.title)}</span>
            <span class="card-subtitle">${esc(groupSubtitle(section))}</span>
          </span>
          <span class="chevron">${icons.chevron}</span>
        </summary>
        <div class="flat-rows inset kb-rows">${rows}</div>
      </details>`
  }
  if (!rows && !intro) return ''
  return `
    <section class="adv-section" id="sec-${section.id}">
      <h3 class="adv-section-title">${tx(section.title)}</h3>
      ${intro}
      ${rows ? `<div class="flat-rows">${rows}</div>` : ''}
    </section>`
}

function pageSections(): SectionMeta[] {
  return sections.filter(section => section.page === tab && (tab !== 'More' || section.more === moreTab))
}

/** Pages with a Reset for their settings. */
function resettablePage(): boolean {
  return tab === 'Graphics' || tab === 'Controls' || (tab === 'More' && moreTab === 'advanced')
}

function isLogOpen(): boolean {
  return tab === 'More' && moreTab === 'log'
}

/** Pages whose rows are settings (re-drawn as values change). */
function isSettingsPage(): boolean {
  return tab === 'Graphics' || tab === 'Controls' || tab === 'Game' || (tab === 'More' && !isLogOpen())
}

function renderPage(): string {
  const tabsHtml = tab === 'More'
    ? `<div class="underline-tabs" role="tablist" aria-label="${tx('More')}">
        ${moreTabs.map(item => `<button type="button" class="underline-tab" role="tab" data-more-tab="${item.id}" aria-selected="${moreTab === item.id}">${tx(item.label)}</button>`).join('')}
      </div>`
    : ''
  const right = `
      <div class="settings-header-right">
        <span class="sync-pill" id="settings-sync-pill"><span class="dot ok"></span><span>${tx('Auto-saved')}</span></span>
        ${tab === 'Graphics' ? recommendButton(' quiet') : ''}
        <button type="button" class="link-btn quiet" id="reset-tab-btn" data-action="reset-tab">${icons.revert}<span>${tx('Reset page')}</span></button>
      </div>`
  return `
    <div class="settings-shell">
      ${tab === 'Fix' ? '' : `<div class="tabs-row">${tabsHtml}${right}</div>`}
      <div class="settings-content" id="settings-content"></div>
    </div>`
}

function drawPageContent(): void {
  if (tab === 'Play') return
  const host = el('settings-content')
  if (!host) return
  for (const btn of document.querySelectorAll<HTMLButtonElement>('[data-more-tab]')) {
    btn.setAttribute('aria-selected', String(btn.dataset.moreTab === moreTab))
  }
  const resetBtn = el<HTMLButtonElement>('reset-tab-btn')
  if (resetBtn) {
    resetBtn.hidden = !resettablePage()
    resetBtn.disabled = tab === 'Controls' && (!bindingsSource || bindingsLoading)
  }
  const sync = el('settings-sync-pill')
  if (sync) sync.hidden = isLogOpen()
  el('canvas')?.classList.toggle('is-console', isLogOpen())
  if (isLogOpen()) {
    if (!el('log-console')) {
      host.innerHTML = pageSections().map(renderSectionHtml).join('')
      appendConsoleLines(logLines, true)
      wireConsoleScroll()
    }
    updateChrome()
    return
  }
  const wantsBindings = tab === 'Controls' || (tab === 'Game' && config.launch.trainer)
  if (wantsBindings && !bindingsState && !bindingsLoading && !bindingsError) void refreshBindings()
  host.innerHTML = pageSections().map(renderSectionHtml).join('')
  if (tab === 'Fix') drawRuntimeProgress()
  updateChrome()
  if (pendingJump) requestAnimationFrame(() => tryJump())
}

/* ---------------------------------------------------------------------------
 * Search: finds any row by its words, opens its page and points at it
 * ------------------------------------------------------------------------ */

interface SearchHit {
  row: string
  label: string
  place: string
}

/** A row's name and description in English (translated for matching and showing). */
function rowText(id: string): { label: string; desc: string } | null {
  if (id.startsWith('path:')) {
    const field = pathFields.find(f => f.key === id.slice(5))
    return field ? { label: field.label, desc: field.help } : null
  }
  if (id.startsWith('key:')) {
    const action = keybindGroups.flatMap(group => group.actions).find(item => item.key === id.slice(4))
    return action ? { label: action.label, desc: action.description } : null
  }
  if (id.startsWith('raw:')) {
    const def = definitions.get(id.slice(4))
    return def ? { label: def.label, desc: def.description } : null
  }
  const custom = CUSTOM_ROWS.get(id)
  if (custom) return { label: custom.label, desc: custom.description }
  const field = launchFields.find(f => f.key === id)
  if (field) return { label: rowLabel(id, field.label), desc: field.description }
  const def = definitions.get(id)
  if (def) return { label: rowLabel(id, def.label), desc: friendlyDescriptions[id] ?? def.description }
  return null
}

/** "Page › Section" for a row, translated. */
function placeOf(row: string): string {
  const section = sectionOf(row)
  if (!section) return ''
  const page = t(pages.find(p => p.id === section.page)?.label ?? section.page)
  const moreLabel = section.more ? t(moreTabs.find(m => m.id === section.more)?.label ?? '') : ''
  const title = t(section.title)
  return [page, moreLabel, title !== page && title !== moreLabel ? title : ''].filter(Boolean).join(' › ')
}

function searchRows(query: string): SearchHit[] {
  const words = query.toLowerCase().trim().split(/\s+/).filter(Boolean)
  if (!words.length) return []
  const scored: { hit: SearchHit; score: number; order: number }[] = []
  const consider = (row: string, base: string, text: { label: string; desc: string }, extra = ''): void => {
    const section = sectionOf(base)
    if (!section) return
    const label = t(text.label)
    const names = `${label} ${text.label}`.toLowerCase()
    const hay = [names, text.desc, t(text.desc), rowWords[row] ?? '', section.title, t(section.title), row, extra].join(' ').toLowerCase()
    if (!words.every(word => hay.includes(word))) return
    const first = words[0]
    // Advanced rows rank under the everyday ones that match as well.
    const score = (label.toLowerCase().startsWith(first) || text.label.toLowerCase().startsWith(first)
      ? 3
      : words.every(word => names.includes(word)) ? 2 : 1) - (section.more === 'advanced' ? 1.5 : 0)
    scored.push({ hit: { row, label, place: placeOf(base) }, score, order: scored.length })
  }
  for (const section of sections) {
    for (const row of section.rows) {
      // The other key style's rows are not on the page, nor another system's.
      if (!rowInStyle(row)) continue
      if (row.startsWith('linux:') ? !onLinux() : row === 'nvprofile' && onLinux()) continue
      if (row === 'raw') {
        for (const def of definitions.values()) {
          if (def.advanced) consider('raw:' + def.key, 'raw', { label: def.label, desc: def.description }, [advancedGroup(def), ...def.choices].join(' '))
        }
        continue
      }
      const text = rowText(row)
      if (text) consider(row, row, text, launchFields.find(f => f.key === row)?.choices?.map(c => c[1]).join(' ') ?? '')
    }
  }
  for (const check of setupChecks) consider('check:' + check.id, 'fix:pc', { label: check.title, desc: backendText(check.detail) })
  for (const pkg of packages) consider('pkg:' + pkg.id, 'fix:downloads', { label: pkg.title, desc: pkg.detail })
  return scored
    .sort((a, b) => b.score - a.score || a.order - b.order)
    .slice(0, 8)
    .map(item => item.hit)
}

function drawFinder(): void {
  const list = el('finder-list')
  const input = el<HTMLInputElement>('finder-input')
  if (!list || !input) return
  const open = finder.query.trim().length > 0
  list.hidden = !open
  input.setAttribute('aria-expanded', String(open))
  if (!open) {
    list.innerHTML = ''
    return
  }
  list.innerHTML = finder.hits.length
    ? finder.hits.map((hit, index) => `
        <button type="button" class="finder-hit" role="option" id="finder-hit-${index}" data-go-row="${esc(hit.row)}" aria-selected="${index === finder.active}" tabindex="-1">
          <span class="finder-hit-label">${esc(hit.label)}</span>
          <span class="finder-hit-place">${esc(hit.place)}</span>
        </button>`).join('')
    : `<div class="finder-empty">${tx('No settings match “{0}”.', finder.query.trim())}</div>`
  if (finder.hits.length) input.setAttribute('aria-activedescendant', 'finder-hit-' + finder.active)
  else input.removeAttribute('aria-activedescendant')
}

function closeFinder(clear = true): void {
  const input = el<HTMLInputElement>('finder-input')
  if (clear) {
    finder = { query: '', hits: [], active: 0 }
    if (input) input.value = ''
  }
  const list = el('finder-list')
  if (list) list.hidden = true
  input?.setAttribute('aria-expanded', 'false')
}

let pendingJump: { row: string; base: string; section: string } | null = null

/** Scrolls to the row a search went to once it is drawn (bindings load later). */
function tryJump(final = false): void {
  const jump = pendingJump
  if (!jump) return
  const target = document.querySelector<HTMLElement>(`#pane [data-row-key="${CSS.escape(jump.row)}"]`) ??
    document.querySelector<HTMLElement>(`#pane [data-row-key="${CSS.escape(jump.base)}"]`) ??
    (final ? el('sec-' + jump.section) : null)
  if (!target) return
  pendingJump = null
  target.scrollIntoView({ block: 'center' })
  target.classList.remove('is-found')
  void target.offsetWidth
  target.classList.add('is-found')
  window.setTimeout(() => target.classList.remove('is-found'), 1800)
}

/** Opens the page a row lives on (and its group), scrolls to it and lights it up briefly. */
function goToRow(row: string): void {
  const base = row.startsWith('raw:') ? 'raw' : row.startsWith('check:') ? 'fix:pc' : row.startsWith('pkg:') ? 'fix:downloads' : row
  const section = sectionOf(base)
  if (!section) return
  capturingBind = null
  if (section.collapsible) openGroups.add(section.id)
  if (base === 'raw') rawOpen = true
  if (section.more) moreTab = section.more
  pendingJump = { row, base, section: section.id }
  if (tab !== section.page) selectTab(section.page)
  else drawPageContent()
  requestAnimationFrame(() => tryJump())
  window.setTimeout(() => tryJump(true), 1500)
}

function syncSliderInPlace(key: string): void {
  const current = settingValue(key)
  const slider = document.querySelector<HTMLInputElement>(`input[data-slider="${CSS.escape(key)}"]`)
  if (!slider) return
  const sl = formatSliderReadout(key, current)
  slider.value = String(sl.index)
  slider.style.setProperty('--fill', `${sl.pct}%`)
  slider.classList.toggle('is-default', sl.isDefault)
  const readout = el('slider-readout-' + key)
  if (readout) {
    readout.textContent = sl.text
    readout.classList.toggle('is-default', sl.isDefault)
  }
  const row = slider.closest<HTMLElement>('.setting-row')
  if (row) row.classList.toggle('is-modified', isTitleModified(key))
}

function refreshSettingsViewPreservingFocus(): void {
  if (tab === 'Play') {
    updateQuickGraphics()
    return
  }
  if (!isSettingsPage()) return
  const activeEl = document.activeElement
  const activeKey =
    activeEl instanceof HTMLElement
      ? activeEl.id || activeEl.dataset.segKey || activeEl.dataset.option || activeEl.dataset.setting
      : undefined
  const activeSegVal = activeEl instanceof HTMLElement ? activeEl.dataset.segValue : undefined
  drawPageContent()
  if (activeKey) {
    const nextFocus = activeSegVal
      ? document.querySelector<HTMLElement>(
          `button[data-seg-key="${CSS.escape(activeKey)}"][data-seg-value="${CSS.escape(activeSegVal)}"]`,
        )
      : el(activeKey)
    nextFocus?.focus({ preventScroll: true })
  }
}

/* ============================================================================
 * RUNTIMES VIEW
 * ============================================================================ */

function runtimeFolderFor(pkg: Package): string {
  const root = beerRootDir()
  if (!root) return ''
  return pkg.folder ? `${root}\\${pkg.folder}` : root
}

function renderRuntimeBadgeHtml(status: string, needed = true): string {
  if (status === 'Verified') return `${icons.shieldCheck}<span>${tx('SHA-256 Verified')}</span>`
  if (status === 'Downloading') return `<span class="dot live"></span><span>${tx('Downloading')}</span>`
  if (status === 'Installed') return `<span class="dot warn"></span><span>${tx('Hash Mismatch')}</span>`
  if (!needed) return `<span class="dot hollow"></span><span>${tx('Not needed')}</span>`
  return `<span class="dot hollow"></span><span>${tx('Missing')}</span>`
}

function renderRuntimes(): string {
  const root = beerRootDir()
  const neededIds = neededRuntimeIds()
  const needed = neededPackages()
  const missingCount = needed.filter(p => p.status !== 'Verified').length
  const verifiedCount = needed.filter(p => p.status === 'Verified').length
  const canInstallAll = missingCount > 0 && !!config.paths.beerExe

  const listHtml = packages.length
    ? packages
        .map(pkg => {
          const isDownloading = runtimeBusy && runtimeProgress?.id === pkg.id
          const status = isDownloading ? 'Downloading' : pkg.status
          const installLabel = pkg.status === 'Installed' ? t('Repair') : t('Install')
          const highlight = runtimeHighlights[pkg.id]
          const folderDisp = pkg.folder ? `${pkg.folder}\\` : '.\\'
          const dotCls =
            status === 'Verified'
              ? 'ok'
              : status === 'Downloading'
                ? 'live'
                : status === 'Installed'
                  ? 'warn'
                  : 'hollow'
          const isNeeded = neededIds.has(pkg.id)
          const optional = !isNeeded && pkg.status === 'Missing'
          const missingNote = optional
            ? t('Not used by this PC or your settings. Install it if you switch to it.')
            : pkg.missing.length
              ? t('Missing: {0}', pkg.missing.join(', '))
              : ''
          const mismatchNote = pkg.mismatched.length ? t('SHA-256 differs: {0}', pkg.mismatched.join(', ')) : ''

          return `
            <article class="runtime-row" data-row-key="pkg:${esc(pkg.id)}">
              <div class="runtime-info">
                <div class="runtime-title-line">
                  <span class="dot ${dotCls}" id="rt-dot-${esc(pkg.id)}"></span>
                  <h2 class="runtime-title">${tx(pkg.title)}</h2>
                  ${highlight ? `<span class="runtime-tag">${tx(highlight)}</span>` : ''}
                  <span class="runtime-folder-tag">${esc(folderDisp)}</span>
                </div>
                <p class="runtime-detail">${tx(pkg.detail)}</p>
                ${missingNote ? `<p class="runtime-files-note">${esc(missingNote)}</p>` : ''}
                ${mismatchNote ? `<p class="runtime-files-note">${esc(mismatchNote)}</p>` : ''}
              </div>
              <div class="runtime-actions">
                <span class="verify-badge" id="badge-${esc(pkg.id)}" data-status="${esc(status)}">${renderRuntimeBadgeHtml(status, !optional)}</span>
                ${
                  pkg.status !== 'Verified'
                    ? `<button type="button" class="btn sm${optional ? '' : ' primary'}" data-runtime="${esc(pkg.id)}" data-unavailable="${!config.paths.beerExe}">${icons.download}<span>${installLabel}</span></button>`
                    : ''
                }
                <button type="button" class="btn sm" data-runtime="import" data-package="${esc(pkg.id)}" data-unavailable="${!config.paths.beerExe}" title="${tx('Import local verified files')}">
                  ${icons.upload}<span>${tx('Import')}</span>
                </button>
                <button type="button" class="btn sm ghost" data-open-runtime-folder="${esc(pkg.id)}" ${!root ? 'disabled' : ''} title="${tx('Open {0}', runtimeFolderFor(pkg) || t('runtime folder'))}">
                  ${icons.folder}<span>${tx('Folder')}</span>
                </button>
              </div>
              <div class="runtime-progress-slot" id="progress-${esc(pkg.id)}" hidden>
                <div class="runtime-progress-meta">
                  <span id="progress-label-${esc(pkg.id)}"></span>
                  <span id="progress-pct-${esc(pkg.id)}"></span>
                </div>
                <div class="progress-track indeterminate" id="progress-track-${esc(pkg.id)}">
                  <div class="progress-fill" id="progress-fill-${esc(pkg.id)}"></div>
                </div>
              </div>
            </article>`
        })
        .join('')
    : `<div class="empty-state">${runtimeLoading ? t('Verifying local runtime SHA-256 digests…') : t('Configure beer.exe first to inspect runtimes.')}</div>`

  return `
    <div class="runtimes-stack">
      <section class="runtimes-header-bar">
        <div class="runtimes-summary">
          <div class="runtimes-summary-top">
            <span class="card-title">${tx('Downloads')}</span>
            <span class="readiness-pill">
              <span class="dot ${verifiedCount === needed.length && needed.length > 0 ? 'ok' : 'warn'}"></span>
              <span>${tx('{0}/{1} Verified', verifiedCount, needed.length)}</span>
            </span>
          </div>
          <div class="runtimes-dir">
            <span class="runtimes-dir-text" title="${esc(root || t('Not configured'))}">${esc(root || t('Configure beer.exe to set runtime directory'))}</span>
            ${root ? `<button type="button" class="btn sm icon-only ghost" data-action="copy-runtime-dir" title="${tx('Copy runtime folder path')}" aria-label="${tx('Copy runtime folder path')}">${icons.copy}</button>` : ''}
          </div>
          <p class="runtime-detail">${tx('Each file comes from its official source, is checked against a known SHA-256 and is placed where Beer loads it.')}</p>
        </div>
        <div class="runtimes-top-actions">
          <button type="button" class="btn sm" data-action="refresh-runtimes"${runtimeLoading ? ' disabled' : ''}>
            ${icons.refresh}<span>${tx('Recheck')}</span>
          </button>
          <button type="button" class="btn sm" data-open-runtime-folder="" ${!root ? 'disabled' : ''}>
            ${icons.folder}<span>${tx('Open Folder')}</span>
          </button>
          <button type="button" class="btn primary" data-runtime="needed" data-unavailable="${!canInstallAll}">
            ${icons.download}<span>${missingCount > 0 ? t('Install needed ({0})', missingCount) : t('Everything needed is installed')}</span>
          </button>
        </div>
      </section>

      <section class="card" id="runtime-list" aria-label="${tx('Runtime packages')}">
        ${listHtml}
      </section>
    </div>`
}

function drawRuntimeProgress(): void {
  for (const pkg of packages) {
    const slot = el('progress-' + pkg.id)
    const badge = el('badge-' + pkg.id)
    const dot = el('rt-dot-' + pkg.id)
    if (!slot || !badge) continue

    const update = runtimeProgress
    if (runtimeBusy && update?.id === pkg.id) {
      slot.hidden = false
      badge.dataset.status = 'Downloading'
      badge.innerHTML = renderRuntimeBadgeHtml('Downloading')
      if (dot) dot.className = 'dot live'

      const labelEl = el('progress-label-' + pkg.id)
      const pctEl = el('progress-pct-' + pkg.id)
      const track = el('progress-track-' + pkg.id)
      const fill = el('progress-fill-' + pkg.id)

      const sizeText = update.total
        ? `${formatBytes(update.bytes)} / ${formatBytes(update.total)}`
        : update.bytes > 0
          ? formatBytes(update.bytes)
          : ''
      const message = backendText(update.message)
      if (labelEl) labelEl.textContent = sizeText ? `${message} · ${sizeText}` : message

      const hasTotal = update.total != null && update.total > 0
      const pct = hasTotal ? Math.min(100, Math.round((Math.min(update.bytes, update.total!) / update.total!) * 100)) : null
      if (pctEl) pctEl.textContent = pct != null ? `${pct}%` : '…'
      if (track && fill) {
        track.classList.toggle('indeterminate', !hasTotal)
        fill.style.width = pct != null ? `${pct}%` : '34%'
      }
    } else {
      slot.hidden = true
      badge.dataset.status = pkg.status
      badge.innerHTML = renderRuntimeBadgeHtml(pkg.status)
      if (dot) {
        dot.className = 'dot ' + (pkg.status === 'Verified' ? 'ok' : pkg.status === 'Installed' ? 'warn' : 'hollow')
      }
    }
  }
}

/* ============================================================================
 * CONSOLE VIEW
 * ============================================================================ */

function filteredLogs(): StoredLogLine[] {
  if (logFilter === 'all') return logLines
  return logLines.filter(line => line.category === logFilter)
}

function logFilterCounts(): { all: number; game: number; shaders: number } {
  let game = 0
  let shaders = 0
  for (const line of logLines) {
    if (line.category === 'shaders') shaders++
    else game++
  }
  return { all: logLines.length, game, shaders }
}

function formatPlainLog(line: StoredLogLine): string {
  return `[${line.timestamp}] [${line.source}] ${line.text}\n`
}

function createLogRowElement(line: StoredLogLine): HTMLDivElement {
  const row = document.createElement('div')
  row.className = 'log-row'
  row.dataset.source = line.source

  const time = document.createElement('span')
  time.className = 'log-time'
  time.textContent = line.timestamp

  const src = document.createElement('span')
  src.className = 'log-src'
  src.textContent = line.source === 'stdout' ? 'OUT' : line.source === 'stderr' ? 'ERR' : 'SYS'

  const msg = document.createElement('span')
  msg.className = 'log-msg'
  msg.textContent = line.text

  row.append(time, src, msg)
  return row
}

function updateConsoleFilterCounts(): void {
  const counts = logFilterCounts()
  const cAll = el('log-count-all')
  const cGame = el('log-count-game')
  const cShaders = el('log-count-shaders')
  if (cAll) cAll.textContent = String(counts.all)
  if (cGame) cGame.textContent = String(counts.game)
  if (cShaders) cShaders.textContent = String(counts.shaders)
  if (isLogOpen()) {
    const meta = el('topbar-meta')
    if (meta) meta.textContent = getTopbarSubtitle()
  }
}

function renderConsole(): string {
  const counts = logFilterCounts()
  return `
    <div class="console-shell">
      <div class="console-toolbar">
        <div class="pill-bar" role="group" aria-label="${tx('Console output filter')}">
          <button type="button" class="filter-pill" data-log-filter="all" aria-pressed="${logFilter === 'all'}">
            <span>${tx('All')}</span><span class="filter-pill-count" id="log-count-all">${counts.all}</span>
          </button>
          <button type="button" class="filter-pill" data-log-filter="game" aria-pressed="${logFilter === 'game'}">
            <span>${tx('Game')}</span><span class="filter-pill-count" id="log-count-game">${counts.game}</span>
          </button>
          <button type="button" class="filter-pill" data-log-filter="shaders" aria-pressed="${logFilter === 'shaders'}">
            <span>${tx('Shaders')}</span><span class="filter-pill-count" id="log-count-shaders">${counts.shaders}</span>
          </button>
        </div>
        <div class="console-actions">
          <button type="button" class="filter-pill" id="toggle-autoscroll" data-action="toggle-autoscroll" aria-pressed="${autoScroll}">
            <span>${tx('Auto-scroll')}</span>
          </button>
          <button type="button" class="btn sm" id="copy-logs-btn" data-action="copy-logs">${icons.copy}<span>${tx('Copy')}</span></button>
          <button type="button" class="btn sm" data-action="clear-logs">${tx('Clear')}</button>
          <button type="button" class="btn sm" data-action="open-logs">${icons.folder}<span>${tx('Open Logs Folder')}</span></button>
        </div>
      </div>
      <div class="console-surface">
        <div class="console-output" id="log-console" role="log" aria-label="${tx('Process output')}" tabindex="0"></div>
        <button type="button" class="btn sm primary jump-latest" id="jump-latest" data-action="jump-latest" hidden>${tx('Jump to latest')}</button>
      </div>
    </div>`
}

function appendConsoleLines(lines: StoredLogLine[], reset = false): void {
  const output = el('log-console')
  if (!output) return

  const matching = logFilter === 'all' ? lines : lines.filter(l => l.category === logFilter)

  if (reset) {
    output.replaceChildren()
    if (!matching.length) {
      output.innerHTML = `<div class="console-empty">${tx('No logs yet. Start the game or prepare shaders.')}</div>`
      return
    }
  } else {
    if (!matching.length) return
    const empty = output.querySelector('.console-empty')
    if (empty) empty.remove()
  }

  const fragment = document.createDocumentFragment()
  for (const line of matching) fragment.append(createLogRowElement(line))
  output.append(fragment)

  while (output.childElementCount > MAX_LOG_LINES) {
    output.firstElementChild?.remove()
  }

  if (autoScroll) {
    output.scrollTop = output.scrollHeight
    const jump = el('jump-latest')
    if (jump) jump.hidden = true
  }
}

/* ============================================================================
 * PALETTE STUDIO (Slide-over Drawer)
 * ============================================================================ */

function setPaletteOpen(next: boolean): void {
  paletteOpen = next
  const drawer = el('palette-drawer')
  const backdrop = el('drawer-backdrop')
  const trigger = el('palette-trigger')
  if (drawer) {
    drawer.classList.toggle('open', next)
    drawer.setAttribute('aria-hidden', String(!next))
  }
  if (backdrop) backdrop.classList.toggle('open', next)
  if (trigger) trigger.setAttribute('aria-expanded', String(next))

  if (next) {
    drawPaletteDrawer()
    window.setTimeout(() => {
      drawer?.querySelector<HTMLElement>('button, input')?.focus()
    }, 50)
  } else {
    trigger?.focus()
  }
}

function drawPaletteDrawer(): void {
  const body = el('palette-drawer-body')
  const resetBtn = el<HTMLButtonElement>('palette-reset-btn')
  if (!body) return

  const activePreset = detectActivePreset(config.theme)
  const custom = hasCustomTokenOverrides(config.theme)
  const resolved = resolveEffectiveTokens(config.theme)

  const presetsHtml = PALETTE_PRESETS.map(preset => {
    const isPressed = preset.id === activePreset && !custom
    return `
      <button type="button" class="preset-card" data-preset="${preset.id}" aria-pressed="${isPressed}">
        <span class="preset-card-left">
          <span class="preset-chip" aria-hidden="true">
            <span style="background:${preset.tokens.bg}"></span>
            <span style="background:${preset.tokens.surface}"></span>
            <span style="background:${preset.tokens.accent}"></span>
          </span>
          <span>
            <span class="preset-name">${tx(preset.name)}</span><br>
            <span class="preset-tagline">${tx(preset.tagline)}</span>
          </span>
        </span>
        <span class="preset-check">${icons.check}</span>
      </button>`
  }).join('')

  const coreHtml = CORE_TOKEN_KEYS.map(key => {
    const meta = THEME_TOKENS.find(t => t.key === key)!
    const val = resolved[key]
    return `
      <div class="swatch-field">
        <span class="swatch-field-label">${tx(meta.label)}</span>
        <div class="swatch-input-row">
          <input type="color" class="swatch-picker" data-swatch-picker="${key}" value="${val}" aria-label="${tx('{0} color picker', t(meta.label))}">
          <input type="text" class="swatch-hex" data-swatch-hex="${key}" value="${val}" maxlength="7" spellcheck="false" aria-label="${tx('{0} hex', t(meta.label))}">
        </div>
      </div>`
  }).join('')

  const allTokensHtml = THEME_TOKENS.map(meta => {
    const val = resolved[meta.key]
    return `
      <div class="token-row">
        <span class="token-row-label" title="--${meta.key}">${tx(meta.label)}</span>
        <input type="color" class="swatch-picker" data-swatch-picker="${meta.key}" value="${val}" aria-label="${tx('{0} picker', t(meta.label))}">
        <input type="text" class="swatch-hex" data-swatch-hex="${meta.key}" value="${val}" maxlength="7" spellcheck="false" aria-label="${tx('{0} hex', t(meta.label))}">
      </div>`
  }).join('')

  body.innerHTML = `
    <div>
      <div class="drawer-section-label">${tx('Color Presets')}</div>
      <div class="preset-list">${presetsHtml}</div>
    </div>
    <div>
      <div class="drawer-section-label">${tx('Quick Swatches')}</div>
      <div class="swatch-grid">${coreHtml}</div>
    </div>
    <details class="tokens-disclosure" id="palette-tokens-disclosure"${tokensOpen ? ' open' : ''}>
      <summary>
        <span>${tx('All 14 CSS Tokens')}</span>
        <span class="chevron">${icons.chevron}</span>
      </summary>
      <div class="token-list">${allTokensHtml}</div>
    </details>`

  if (resetBtn) {
    resetBtn.textContent = custom ? t('Reset Overrides') : t('Reset Default')
    resetBtn.disabled = !custom && activePreset === 'beer'
  }
}

function applyTokenColorChange(tokenKey: string, hexValue: string, fromCoreAccent = false): void {
  const normalized = normalizeHex(hexValue)
  if (!isValidHex(normalized)) return

  if (detectActivePreset(config.theme) === 'ink') {
    const inkTokens = getPreset('ink').tokens
    config.theme.colors = { ...inkTokens, ...config.theme.colors }
  }

  config.theme.colors[tokenKey] = normalized

  if (fromCoreAccent && tokenKey === 'accent') {
    const autoInk = contrastInkForHex(normalized)
    config.theme.colors['accent-fg'] = autoInk
    for (const input of document.querySelectorAll<HTMLInputElement>(
      `[data-swatch-picker="accent-fg"], [data-swatch-hex="accent-fg"]`,
    )) {
      input.value = autoInk
      input.removeAttribute('aria-invalid')
    }
  }

  for (const input of document.querySelectorAll<HTMLInputElement>(
    `[data-swatch-picker="${CSS.escape(tokenKey)}"], [data-swatch-hex="${CSS.escape(tokenKey)}"]`,
  )) {
    if (document.activeElement !== input) input.value = normalized
    input.removeAttribute('aria-invalid')
  }

  applyThemeToDocument(config.theme)
  updatePaletteTrigger()

  const activePreset = detectActivePreset(config.theme)
  const custom = hasCustomTokenOverrides(config.theme)
  for (const btn of document.querySelectorAll<HTMLButtonElement>('.preset-card[data-preset]')) {
    btn.setAttribute('aria-pressed', String(btn.dataset.preset === activePreset && !custom))
  }
  const resetBtn = el<HTMLButtonElement>('palette-reset-btn')
  if (resetBtn) {
    resetBtn.textContent = custom ? t('Reset Overrides') : t('Reset Default')
    resetBtn.disabled = !custom && activePreset === 'beer'
  }

  scheduleColorSave()
}

/* ============================================================================
 * Main View Renderer
 * ============================================================================ */

function renderPane(): void {
  const canvas = el('canvas')
  const pane = el('pane')
  if (!canvas || !pane) return

  canvas.classList.toggle('is-console', isLogOpen())
  pane.setAttribute('aria-labelledby', 'tab-' + tab)

  if (tab === 'Play') {
    pane.innerHTML = renderPlay()
  } else {
    pane.innerHTML = renderPage()
    drawPageContent()
  }

  updateChrome()
  // The onboarding's setup step shows Home's checklist: kept in step with it.
  const onboard = el('onboard-checklist')
  if (onboard) onboard.innerHTML = renderChecklistInner()
}

function wireConsoleScroll(): void {
  const output = el('log-console')
  if (!output) return
  output.addEventListener('scroll', () => {
    const atBottom = output.scrollHeight - output.scrollTop - output.clientHeight < 36
    const jump = el('jump-latest')
    if (!atBottom && autoScroll) {
      autoScroll = false
      const btn = el('toggle-autoscroll')
      if (btn) btn.setAttribute('aria-pressed', 'false')
      if (jump) jump.hidden = false
    } else if (atBottom && !autoScroll) {
      if (jump) jump.hidden = true
    }
  })
}

/* ============================================================================
 * Backend Data Sync & IPC Actions
 * ============================================================================ */

async function refreshReady(): Promise<void> {
  const allKeys: (keyof Paths)[] = ['gameDir', 'beerExe', 'dataDir', 'cacheDir', 'bindings', 'shaderReplace']
  const requiredKeys = REQUIRED_PATHS
  const snapshot = allKeys.map(k => config.paths[k])

  const results = await Promise.allSettled(
    allKeys.map((key, i) => invoke<void>('check_path', { key, path: snapshot[i] })),
  )

  if (allKeys.some((k, i) => config.paths[k] !== snapshot[i])) return

  const wasReady = ready
  allKeys.forEach((key, i) => {
    const field = pathFields.find(f => f.key === key)!
    const raw = snapshot[i]
    const res = results[i]
    if (res.status === 'fulfilled') {
      if (field.optional && !raw) {
        pathStates[key] = { state: 'optional', detail: key === 'shaderReplace' ? 'Auto' : 'Optional' }
      } else {
        pathStates[key] = { state: 'ok', detail: field.optional ? 'Active' : 'Ready' }
      }
    } else {
      const reason = String(res.reason ?? 'Invalid path')
      pathStates[key] = {
        state: raw ? 'error' : 'missing',
        detail: raw ? reason : 'Not set',
      }
    }
  })

  try {
    texpackStatus = await invoke<TexpackStatus>('texpack_status', { config })
  } catch {
    texpackStatus = undefined
  }
  await refreshTruekeys()
  await refreshTrainer()
  ready = computeReady()
  if (tab === 'Play' && (wasReady !== ready || !ready)) {
    renderPane()
  } else if (tab === 'Play') {
    updateFactsBar()
    updateChrome()
  } else {
    drawPageContent()
  }
}

const REQUIRED_PATHS: (keyof Paths)[] = ['gameDir', 'beerExe', 'dataDir', 'cacheDir']

/** Whether Play can start: the paths, the texture tables and the input chosen. */
function computeReady(): boolean {
  return (
    REQUIRED_PATHS.every(k => pathStates[k].state === 'ok') &&
    texpackStatus?.state === 'ok' &&
    !!config.launch.input &&
    (!config.launch.trueKeys || truekeysState === 'installed')
  )
}

/** Home's TrueKeys row: with keyboard & mouse chosen, the option on, or TrueKeys found in the game folder. */
function renderTruekeysStep(): HomeStep | null {
  const on = config.launch.trueKeys
  const found = truekeysState === 'installed'
  if (config.launch.input !== 'keyboard' && !on && !found) return null
  const toggle = `<label class="switch" title="${tx('Native keyboard & mouse (TrueKeys)')}">
      <input type="checkbox" data-option="trueKeys"${on ? ' checked' : ''}${truekeysBusy ? ' disabled' : ''}>
      <span class="switch-track"></span>
    </label>`
  const busyText = truekeysBusy === 'install' ? t('Installing TrueKeys…') : truekeysBusy === 'uninstall' ? t('Removing TrueKeys…') : ''
  if (!on && found) {
    return {
      id: 'truekeys',
      state: 'optional',
      title: t('TrueKeys found in the game folder'),
      detail: busyText || t("Beer's own keyboard mode stays off while it is there."),
      action: `<span class="save-buttons"><button type="button" class="btn sm ghost" data-action="truekeys-uninstall"${truekeysBusy ? ' disabled' : ''}>${tx('Remove')}</button>${toggle}</span>`,
    }
  }
  if (!on) {
    return { id: 'truekeys', state: 'optional', title: t('Native keyboard & mouse (TrueKeys)'), detail: t('Controllers are ignored while it is on.'), action: toggle }
  }
  if (found) {
    return { id: 'truekeys', state: 'ok', title: t('Native keyboard & mouse (TrueKeys)'), detail: busyText || t('Controllers are ignored while it is on.'), action: toggle }
  }
  const broken = truekeysState === 'broken'
  return {
    id: 'truekeys',
    state: truekeysState === undefined || truekeysBusy ? 'wait' : 'todo',
    title: t('Native keyboard & mouse (TrueKeys)'),
    detail: busyText || (broken ? t("The game's own file is back in place. Reinstall TrueKeys.") : t('Downloads TrueKeys and installs it in the game folder.')),
    action: `<span class="save-buttons"><button type="button" class="btn sm primary" data-action="truekeys-install"${truekeysBusy || !config.paths.gameDir ? ' disabled' : ''}>${icons.download}<span>${broken ? tx('Reinstall') : tx('Install')}</span></button>${toggle}</span>`,
  }
}

async function refreshTruekeys(): Promise<void> {
  try {
    truekeysState = await invoke<'missing' | 'installed' | 'broken'>('truekeys_status', { gameDir: config.paths.gameDir })
  } catch {
    truekeysState = undefined
  }
}

/** Installs or removes TrueKeys, then checks the game folder again. */
async function changeTruekeys(action: 'install' | 'uninstall'): Promise<void> {
  if (truekeysBusy || isBusyProcess()) return
  truekeysBusy = action
  redrawTruekeys()
  try {
    await invoke<string>(action === 'install' ? 'truekeys_install' : 'truekeys_uninstall', {
      gameDir: config.paths.gameDir,
      dataDir: config.paths.dataDir,
    })
    setNotice(action === 'install' ? t('TrueKeys installed.') : t('TrueKeys removed.'))
  } catch (error) {
    setNotice(error, true)
  } finally {
    truekeysBusy = null
    await refreshTruekeys()
    redrawTruekeys()
  }
}

function redrawTruekeys(): void {
  ready = computeReady()
  if (tab === 'Play') renderPane()
  else refreshSettingsViewPreservingFocus()
  updateChrome()
}

/* ---------------------------------------------------------------------------
 * Trainer menu (trainer.rs): off by default; its files copied into the data folder
 * ------------------------------------------------------------------------ */

/** Play's error while the trainer is on and its files are gone (trainer.rs MISSING). */
const TRAINER_MISSING = 'The trainer menu is on but its files are missing. Restore them, or turn it off.'
/** Beer's own F-keys (overlay, screenshots and the like): a trainer key there does both. */
const BEER_FKEYS = ['F5', 'F6', 'F7', 'F8', 'F9', 'F10']
/** The standard gamepad mapping's buttons, by index. */
const PAD_BUTTONS = ['A', 'B', 'X', 'Y', 'LB', 'RB', 'LT', 'RT', 'View', 'Menu', 'LS', 'RS', 'Up', 'Down', 'Left', 'Right']

/** Whether the data folder has the trainer's files; null until checked. */
let trainerInstalled: boolean | null = null
let trainerBusy = false
/** The trainer key being picked: the menu key or the module list key. */
let trainerCapture: 'trainerMenuKey' | 'trainerListKey' | null = null
let trainerPadFrame = 0
let truekeysKeys: string[] = []

async function refreshTrainer(): Promise<void> {
  try {
    const status = await invoke<{ installed: boolean }>('trainer_status', {
      dataDir: config.paths.dataDir,
      beerExe: config.paths.beerExe,
    })
    trainerInstalled = status.installed
  } catch {
    trainerInstalled = null
  }
  if (truekeysState === 'installed') {
    truekeysKeys = await invoke<string[]>('truekeys_keys', { gameDir: config.paths.gameDir }).catch(() => [])
  } else truekeysKeys = []
}

/** Turning it on, and Restore: copies Beer's files into the data folder (adding only). */
async function enableTrainer(): Promise<boolean> {
  if (trainerBusy) return false
  trainerBusy = true
  redrawTrainer()
  try {
    await invoke<string>('trainer_enable', { dataDir: config.paths.dataDir, beerExe: config.paths.beerExe })
    return true
  } catch (error) {
    setNotice(error, true)
    return false
  } finally {
    trainerBusy = false
    await refreshTrainer()
    redrawTrainer()
  }
}

async function setTrainer(on: boolean): Promise<void> {
  config.launch.trainer = on
  if (on && !(await enableTrainer())) {
    config.launch.trainer = false
    redrawTrainer()
    return
  }
  await saveConfig(`${t('Trainer menu')}: ${on ? t('On') : t('Off')}`).catch(() => undefined)
  redrawTrainer()
}

function redrawTrainer(): void {
  if (tab === 'Play') renderPane()
  else refreshSettingsViewPreservingFocus()
  updateChrome()
}

/** Home's trainer row, while it is on. */
function renderTrainerStep(): HomeStep | null {
  if (!config.launch.trainer) return null
  if (trainerInstalled === false) {
    return {
      id: 'trainer',
      state: 'todo',
      title: t('Trainer menu'),
      detail: t('Its files are missing from the data folder.'),
      action: `<button type="button" class="btn sm primary" data-action="trainer-restore"${trainerBusy ? ' disabled' : ''}>${icons.refresh}<span>${tx('Restore trainer files')}</span></button>`,
    }
  }
  return {
    id: 'trainer',
    state: trainerInstalled === null ? 'wait' : 'ok',
    title: t('Trainer menu'),
    detail: t('Open it in the game with {0}.', formatTrainerKey(config.launch.trainerMenuKey || 'U')),
    action: '',
  }
}

function formatTrainerKey(token: string): string {
  return token.startsWith('Pad ') ? t('Controller {0}', token.slice(4)) : formatKeyLabel(token)
}

/** What else uses `token`: Beer's key bindings, its F-keys, TrueKeys or the other trainer key. */
function trainerKeyClash(which: 'trainerMenuKey' | 'trainerListKey', token: string): string {
  if (!token || token.startsWith('Pad ')) return ''
  const want = token.toLowerCase()
  const other = which === 'trainerMenuKey' ? config.launch.trainerListKey : config.launch.trainerMenuKey
  if (other && other.toLowerCase() === want) return t('The other trainer key is {0} too.', formatTrainerKey(token))
  if (BEER_FKEYS.includes(token.toUpperCase())) return t('Beer uses F5 to F10 in the game: one press does both.')
  const bound = ALL_ACTIONS
    .filter(action => rowInStyle('key:' + action.key))
    .filter(action => (bindingsState?.keys[action.key] ?? []).some(key => key.toLowerCase() === want))
    .map(action => t(action.label))
  if (bound.length) return t('Also bound to {0}: one press does both.', bound.slice(0, 3).join(', '))
  if (truekeysKeys.includes(token.toUpperCase())) return t('TrueKeys uses {0} too: one press does both.', formatTrainerKey(token))
  return ''
}

function renderTrainerKeyRow(id: string): string {
  if (!config.launch.trainer) return ''
  const which = id === 'trainer:menuKey' ? 'trainerMenuKey' : 'trainerListKey'
  const fallback = which === 'trainerMenuKey' ? 'U' : 'H'
  const token = config.launch[which] || fallback
  const clash = trainerKeyClash(which, token)
  const capturing = trainerCapture === which
  const control = capturing
    ? `<span class="kb-capture-box">
        <span class="kb-capture-prompt">${tx('Press a key or controller button…')}</span>
        <button type="button" class="btn sm ghost" data-action="trainer-key-cancel">${tx('Cancel')}</button>
      </span>`
    : `<div class="kb-pills">
        <span class="kb-pill${clash ? ' is-conflict' : ''}">
          <button type="button" class="kb-pill-key" data-trainer-key="${which}" title="${esc(clash || t('Click to rebind ({0})', formatTrainerKey(token)))}">${clash ? icons.info : ''}${esc(formatTrainerKey(token))}</button>
        </span>
      </div>`
  const modified = token !== fallback
  return `
    <div class="setting-row${modified ? ' is-modified' : ''}" data-row-key="${id}">
      ${rowInfoHtml({ label: t(CUSTOM_ROWS.get(id)!.label), desc: clash || t(CUSTOM_ROWS.get(id)!.description) })}
      <div class="setting-control-cell">${revertButton('trainer', which, t(CUSTOM_ROWS.get(id)!.label))}${control}</div>
    </div>`
}

function startTrainerCapture(which: 'trainerMenuKey' | 'trainerListKey'): void {
  capturingBind = null
  trainerCapture = which
  drawPageContent()
  // Controller buttons: watch for one going down that was up when the pick began.
  const held = new Set<string>()
  const pads = () => (navigator.getGamepads?.() ?? []).filter((pad): pad is Gamepad => !!pad)
  for (const pad of pads()) pad.buttons.forEach((button, index) => button.pressed && held.add(`${pad.index}:${index}`))
  cancelAnimationFrame(trainerPadFrame)
  const poll = () => {
    if (trainerCapture !== which) return
    for (const pad of pads()) {
      for (const [index, button] of pad.buttons.entries()) {
        const id = `${pad.index}:${index}`
        if (!button.pressed) held.delete(id)
        else if (!held.has(id) && PAD_BUTTONS[index]) return commitTrainerKey('Pad ' + PAD_BUTTONS[index])
      }
    }
    trainerPadFrame = requestAnimationFrame(poll)
  }
  trainerPadFrame = requestAnimationFrame(poll)
}

function stopTrainerCapture(): void {
  trainerCapture = null
  cancelAnimationFrame(trainerPadFrame)
  drawPageContent()
}

function commitTrainerKey(token: string): void {
  const which = trainerCapture
  if (!which) return
  trainerCapture = null
  cancelAnimationFrame(trainerPadFrame)
  void saveTrainerKey(which, token)
}

/** Keeps the key in the launcher's config; the menu's own ini is not written yet (trainer.rs). */
async function saveTrainerKey(which: 'trainerMenuKey' | 'trainerListKey', token: string): Promise<void> {
  config.launch[which] = token
  drawPageContent()
  await saveConfig(`${t(which === 'trainerMenuKey' ? 'Menu key' : 'Module list key')}: ${formatTrainerKey(token)}`).catch(() => undefined)
  await invoke<void>('trainer_keys', {
    dataDir: config.paths.dataDir,
    menu: config.launch.trainerMenuKey,
    list: config.launch.trainerListKey,
  }).catch(() => undefined)
}

/** Asks for texpack.bin, checks it and keeps it beside beer.exe. */
async function locateTexpack(): Promise<void> {
  const chosen = await open({
    title: t('Choose texpack.bin'),
    multiple: false,
    directory: false,
    filters: [
      { name: t('Texture tables'), extensions: ['bin'] },
      { name: t('All files'), extensions: ['*'] },
    ],
  })
  if (typeof chosen !== 'string') return
  texpackBusy = true
  updateFactsBar()
  try {
    texpackStatus = await invoke<TexpackStatus>('texpack_import', { config, path: chosen })
    setNotice(t('texpack.bin verified and saved beside beer.exe.'))
  } catch (error) {
    setNotice(error, true)
  } finally {
    texpackBusy = false
    await refreshReady()
    updateFactsBar()
  }
}

/** The NVIDIA shader heap check alone (Home's checklist). */
async function refreshNvheap(): Promise<void> {
  if (!config.paths.beerExe || (hardware && !isNvidiaGpu())) {
    nvheap = null
  } else {
    try {
      nvheap = await invoke<SetupCheck | null>('nvheap_status', { config })
    } catch {
      nvheap = undefined
    }
  }
  updateFactsBar()
  // The profile row in More shows the same state.
  const row = document.querySelector<HTMLElement>('[data-row-key="nvprofile"]')
  if (row) row.outerHTML = renderLauncherRow('nvprofile')
}

/** Sets the driver's shader heap for beer.exe (one administrator prompt). */
async function setNvheap(): Promise<void> {
  nvheapBusy = true
  updateFactsBar()
  try {
    const message = await invoke<string>('pc_fix', { config, id: 'nvprofile' })
    setNotice(backendText(message))
  } catch (error) {
    setNotice(error, true)
  } finally {
    nvheapBusy = false
    await refreshNvheap()
  }
}

async function refreshSettings(report = false): Promise<void> {
  if (savingCount > 0 || Object.keys(pendingSettingWrites).length > 0 || !config.paths.dataDir) return
  const request = ++settingsRequest
  try {
    const snapshot = await invoke<Values>('load_settings', { dataDir: config.paths.dataDir })
    if (request !== settingsRequest) return
    const changed = JSON.stringify(snapshot) !== JSON.stringify(values)
    values = snapshot
    if (changed) {
      if (tab === 'Play') updateQuickGraphics()
      else refreshSettingsViewPreservingFocus()
    }
    if (report) setNotice(t('Reloaded settings.ini from disk.'))
  } catch (error) {
    if (report && request === settingsRequest) setNotice(error, true)
  }
}

async function changePath(key: keyof Paths | 'mfgUnlocker', value: string): Promise<void> {
  const previous = key === 'mfgUnlocker' ? config.launch.mfgUnlocker : config.paths[key]
  if (value === previous) return
  const input = el<HTMLInputElement>('path-' + key)
  try {
    await invoke<void>('check_path', { key, path: value })
    if (key === 'dataDir') await flushSettingWrites()
    if (key === 'mfgUnlocker') config.launch.mfgUnlocker = value
    else config.paths[key] = value
    if (input) input.value = input.title = value
    setNotice()
    await saveConfig(key === 'mfgUnlocker' ? t('Custom frame gen unlock DLL') : pathFields.find(f => f.key === key)?.label)

    if (key === 'dataDir') {
      settingsRequest++
      values = {}
      await refreshSettings()
      if (previous) {
        setNotice(t('Data folder changed. Existing saves in "{0}" were not moved — use PC Setup → Import Saves if you want to copy them here.', previous))
      }
    }
    // Without a chosen file, the bindings file follows the game and data folders.
    if (key === 'bindings' || key === 'gameDir' || (key === 'dataDir' && config.paths.bindings !== bindingsSource?.path)) {
      bindingsRevision++
      bindingsState = undefined
      bindingsSource = undefined
      bindingsLoading = false
      capturingBind = null
      await refreshBindings()
    }
    if (key === 'beerExe') {
      packages = []
      runtimesChecked = false
      runtimeRequest++
      void refreshRuntimes(tab === 'Fix')
      void refreshNvheap()
    }
    drawPageContent()
    await refreshReady()
  } catch (error) {
    if (input && (key === 'mfgUnlocker' ? config.launch.mfgUnlocker : config.paths[key]) === previous) {
      input.value = previous
    }
    setNotice(error, true)
  }
}

async function pickPath(key: keyof Paths | 'mfgUnlocker'): Promise<void> {
  const field = pathFields.find(f => f.key === key)
  const ext = key === 'mfgUnlocker' ? 'dll' : field?.ext
  const current = key === 'mfgUnlocker' ? config.launch.mfgUnlocker : config.paths[key]
  const chosen = await open({
    title: t('Select {0}', t(field?.label ?? 'Custom frame gen unlock DLL')),
    directory: !ext,
    multiple: false,
    defaultPath: current || undefined,
    filters: ext ? [{ name: t('{0} files', ext.toUpperCase()), extensions: [ext] }] : undefined,
  })
  if (typeof chosen === 'string') await changePath(key, chosen)
}

async function launchProcess(kind: ProcessKind): Promise<void> {
  if (isBusyProcess() || runtimeBusy) return
  if (kind === 'play' && !ready) return
  starting = true
  resetLiveMetrics(kind)
  updateChrome()
  setNotice()

  try {
    await flushSettingWrites()
    await Promise.all([configQueue, settingsQueue])
    await invoke<void>('start_process', { config, kind, changes: {} })
  } catch (error) {
    telemetry.startedAt = null
    if (String(error) === TRUEKEYS_NOT_INSTALLED) {
      setNotice(error, true, [{ label: t('Reinstall TrueKeys'), action: 'truekeys-install', primary: true }])
      await refreshTruekeys()
    } else if (String(error) === TRAINER_MISSING) {
      setNotice(error, true, [{ label: t('Restore trainer files'), action: 'trainer-restore', primary: true }])
      await refreshTrainer()
      redrawTrainer()
    } else setNotice(error, true)
  } finally {
    starting = false
    updateChrome()
  }
}

async function stopProcess(): Promise<void> {
  if (stopping || !process?.active) return
  stopping = true
  updateChrome()
  try {
    await invoke<void>('stop_process')
  } catch (error) {
    stopping = false
    setNotice(error, true)
    updateChrome()
  }
}

async function refreshRuntimes(rerender = true): Promise<void> {
  const request = ++runtimeRequest
  runtimeLoading = true
  if (rerender && tab === 'Fix') drawPageContent()
  try {
    const next = await invoke<Package[]>('runtime_status', { beerExe: config.paths.beerExe })
    if (request === runtimeRequest) {
      packages = next
      runtimesChecked = true
    }
  } catch (error) {
    if (request === runtimeRequest && rerender) setNotice(error, true)
  } finally {
    if (request === runtimeRequest) {
      runtimeLoading = false
      if (tab === 'Play') {
        updateQuickGraphics()
        updateFactsBar()
      } else if (tab === 'Fix' || tab === 'Graphics') {
        drawPageContent()
      } else {
        updateChrome()
      }
    }
  }
}

async function installRuntimeIds(
  ids: string[],
  done = t('Installed and verified the DLSS frame generation runtimes.'),
): Promise<void> {
  if (runtimeBusy || isBusyProcess() || !config.paths.beerExe || !ids.length) return
  runtimeBusy = true
  runtimeRequest++
  runtimeLoading = false
  setNotice()
  updateChrome()

  try {
    const beerExe = config.paths.beerExe
    for (const id of ids) {
      runtimeProgress = { id, message: t('Installing {0}…', id), bytes: 0, total: null }
      updateChrome()
      drawRuntimeProgress()
      packages = await invoke<Package[]>('install_runtimes', { beerExe, id })
    }
    runtimesChecked = true
    setNotice(done)
  } catch (error) {
    setNotice(error, true)
    await refreshRuntimes(false)
  } finally {
    runtimeBusy = false
    runtimeProgress = undefined
    if (tab === 'Play') {
      updateQuickGraphics()
      updateFactsBar()
    } else {
      drawPageContent()
    }
  }
}

async function runRuntimeAction(act: string, id?: string): Promise<void> {
  if (runtimeBusy || isBusyProcess() || !config.paths.beerExe) return
  if (act === 'needed') {
    await installRuntimeIds(neededMissingIds(), t('Runtime installation complete.'))
    return
  }
  let files: string[] = []
  if (act === 'import') {
    const selection = await open({
      title: t('Import runtime files'),
      multiple: true,
      filters: [{ name: t('Runtime files'), extensions: ['dll', 'zip', 'nupkg', 'txt'] }],
    })
    files = Array.isArray(selection) ? selection : selection ? [selection] : []
    if (!files.length || runtimeBusy || isBusyProcess()) return
  }

  runtimeBusy = true
  runtimeRequest++
  runtimeLoading = false
  runtimeProgress = {
    id: id ?? (act === 'all' ? '' : act),
    message: 'Preparing…',
    bytes: 0,
    total: null,
  }
  updateChrome()
  drawRuntimeProgress()
  setNotice()

  try {
    const beerExe = config.paths.beerExe
    packages =
      act === 'import'
        ? await invoke<Package[]>('import_runtime', { beerExe, id, files })
        : await invoke<Package[]>('install_runtimes', { beerExe, id: act === 'all' ? null : act })
    runtimesChecked = true
    setNotice(act === 'import' ? t('Verified and imported runtime files.') : t('Runtime installation complete.'))
  } catch (error) {
    setNotice(error, true)
    await refreshRuntimes(false)
  } finally {
    runtimeBusy = false
    runtimeProgress = undefined
    if (tab === 'Play') {
      updateQuickGraphics()
      updateFactsBar()
    } else {
      drawPageContent()
    }
  }
}

async function openRuntimeFolderDialog(pkgId: string): Promise<void> {
  const root = beerRootDir()
  if (!root) return
  const pkg = packages.find(p => p.id === pkgId)
  const targetDir = pkg && pkg.status !== 'Missing' && pkg.folder ? `${root}\\${pkg.folder}` : root
  try {
    await open({
      title: pkg ? `${t(pkg.title)} — ${targetDir}` : t('Runtime Directory — {0}', root),
      directory: true,
      multiple: false,
      defaultPath: targetDir,
    })
  } catch {
    await open({
      title: t('Runtime Directory — {0}', root),
      directory: true,
      multiple: false,
      defaultPath: root,
    })
  }
}

/* ============================================================================
 * Settings Mutation & Presets
 * ============================================================================ */

function setLaunchOptionValue(key: keyof LaunchOptions, value: string | boolean | number | null): void {
  if (key === 'trainer') {
    void setTrainer(value === true)
    return
  }
  Object.assign(config.launch, { [key]: value })
  if (key === 'trueKeys') {
    // On installs it (a one-time download); off removes it from the game folder.
    void saveConfig(`${t('Native keyboard & mouse (TrueKeys)')}: ${value ? t('On') : t('Off')}`).catch(() => undefined)
    if (value && truekeysState !== 'installed') void changeTruekeys('install')
    else if (!value && truekeysState === 'installed') void changeTruekeys('uninstall')
    else redrawTruekeys()
    return
  }
  if (key === 'input') {
    const wasReady = ready
    ready = computeReady()
    if (tab === 'Play') {
      void saveConfig(`${t('Input')}: ${t(inputLabel(String(value)))}`).catch(() => undefined)
      if (wasReady !== ready) renderPane()
      else {
        updateFactsBar()
        updateChrome()
      }
      return
    }
  }
  const field = launchFields.find(f => f.key === key)
  const label = key === 'resolution' ? t('Resolution') : t(field?.label ?? key)
  const choice = field?.choices?.find(([v]) => v === String(value))?.[1]
  const valStr = typeof value === 'boolean' ? (value ? t('On') : t('Off')) : value == null ? t('Default') : choice ? t(choice) : t(formatChoiceLabel(String(value)))
  void saveConfig(`${label}: ${valStr}`).catch(() => undefined)
  refreshSettingsViewPreservingFocus()
}

function handleLaunchInput(target: HTMLInputElement | HTMLSelectElement, key: keyof LaunchOptions): void {
  if (!target.reportValidity()) return
  const field = launchFields.find(f => f.key === key)
  let value: string | boolean | number | null = target.value
  if (target instanceof HTMLInputElement) {
    if (target.type === 'checkbox') value = target.checked
    else if (target.type === 'number') value = target.value === '' ? null : target.valueAsNumber
  } else if (key === 'subrenderWorkers') {
    value = Number(target.value)
  }
  if (
    typeof value === 'number' &&
    (!Number.isFinite(value) || (field?.control === 'integer' && !Number.isSafeInteger(value)))
  ) {
    setNotice(t('Enter a valid number for {0}.', field?.label ?? key), true)
    return
  }
  if (SHADER_KEY_OPTIONS.has(key) && value !== config.launch[key]) {
    const kept = value
    void confirmShaderKeyChange(t(field?.label ?? key)).then(keep => {
      if (keep) setLaunchOptionValue(key, kept)
      else if (target instanceof HTMLInputElement && target.type === 'checkbox') target.checked = config.launch[key] as boolean
      else target.value = String(config.launch[key])
    })
    return
  }
  setLaunchOptionValue(key, value)
}

function applyBestPreset(): void {
  const nvidia = isNvidiaGpu()
  if (nvidia) {
    config.launch.useMfgUnlocker = true
    void saveConfig(t('Frame gen unlock: On')).catch(() => undefined)
    pendingSettingWrites.upscaler = 'dlss'
    pendingSettingWrites.upscaler_mode = 'quality'
    pendingSettingWrites.frame_generation = '2x'
    pendingSettingWrites.frame_generator = 'dlss'
    pendingSettingWrites.reflex = 'on'
    values.upscaler = 'dlss'
    values.upscaler_mode = 'quality'
    values.frame_generation = '2x'
    values.frame_generator = 'dlss'
    values.reflex = 'on'
    void flushSettingWrites(t('DLSS Quality + DLSS FG 2× + Reflex'))
  } else {
    pendingSettingWrites.upscaler = 'fsr'
    pendingSettingWrites.upscaler_mode = 'quality'
    pendingSettingWrites.frame_generation = '2x'
    pendingSettingWrites.frame_generator = 'fsr'
    values.upscaler = 'fsr'
    values.upscaler_mode = 'quality'
    values.frame_generation = '2x'
    values.frame_generator = 'fsr'
    void flushSettingWrites(t('FSR Quality + FSR FG 2×'))
  }
  refreshSettingsViewPreservingFocus()
}

/** The Reset of a page: its settings back to Beer's defaults (Controls: bindings.ini and the DualSense rows). */
async function resetActivePage(): Promise<void> {
  const resetKeys = (keys: string[]) => {
    let launchChanged = false
    for (const key of keys) {
      if (key === 'resolution') {
        config.launch.resolution = boot.defaultLaunch.resolution
        launchChanged = true
        continue
      }
      const def = definitions.get(key)
      if (def && !def.launchOnly) {
        const target = beerDefault(key)
        if (target === 'default') delete values[key]
        else values[key] = target
        pendingSettingWrites[key] = target
      } else if (key in boot.defaultLaunch && key !== 'input') {
        Object.assign(config.launch, { [key]: boot.defaultLaunch[key as keyof LaunchOptions] })
        launchChanged = true
      }
    }
    return launchChanged
  }

  const rows = pageSections().flatMap(section => section.rows)
  const tabLabel = tab === 'More' ? 'Advanced' : pages.find(page => page.id === tab)?.label ?? ''
  let launchChanged = false
  if (tab === 'Controls') {
    capturingBind = null
    launchChanged = resetKeys(rows.filter(row => row.startsWith('ds')))
    if (launchChanged) await saveConfig(t('{0} reset', t(tabLabel)))
    await persistBindings(t('Keybinds reset'), true)
    return
  }
  launchChanged = resetKeys([
    ...rows.filter(row => row !== 'raw'),
    ...(rows.includes('raw') ? [...definitions.values()].filter(d => d.advanced).map(d => d.key) : []),
  ])

  drawPageContent()
  if (launchChanged) await saveConfig(t('{0} reset', t(tabLabel)))
  await flushSettingWrites(t('{0} reset', t(tabLabel)))
}

/* ============================================================================
 * PC Setup
 * ============================================================================ */

let setupChecks: SetupCheck[] = []
let setupLoading = false
let setupBusy: string | null = null
let setupResults: Record<string, string> = {}
let saveSources: SaveSource[] | null = null

interface SaveBackup {
  id: string
  created: number
  slots: number
  reason: 'import' | 'restore' | 'manual' | 'update'
}
/** Save backups, newest first, for Game's Saves rows; `null` until loaded. */
let saveBackups: SaveBackup[] | null = null

/** A Beer version kept as files in the versions folder (`updater::versions`). */
interface KeptVersion {
  version: string
  current: boolean
  /** Its shader translator, when its folder records one. */
  shaderTranslator: string | null
}
let keptVersions: KeptVersion[] | null = null

async function refreshVersions(): Promise<void> {
  keptVersions = config.paths.beerExe
    ? await invoke<KeptVersion[]>('list_versions', { beerExe: config.paths.beerExe }).catch(() => [])
    : []
}

/** More's Switch version row: each kept version, with Switch. */
function renderVersionsRow(key: string): string {
  const list = keptVersions ?? []
  const desc =
    keptVersions === null
      ? t('Looking for kept versions…')
      : list.some(v => !v.current)
        ? undefined
        : t('No other versions yet. Put a version\'s beer-win64.zip and SHA256SUMS.txt in versions\\<version>\\ beside beer.exe.')
  const busy = updateInstalling || isBusyProcess() || runtimeBusy
  const head = customRowHtml(key, '', { desc })
  const rows = list.map(kept => `
      <div class="setting-row save-source-row">
        ${rowInfoHtml({ label: `Beer v${esc(kept.version)}`, desc: kept.current ? t('Running now') : undefined, dot: false })}
        <div class="setting-control-cell">
          ${kept.current ? '' : `<button type="button" class="btn sm" data-action="version-switch" data-version="${esc(kept.version)}"${busy ? ' disabled' : ''}>${icons.revert}<span>${tx('Switch')}</span></button>`}
        </div>
      </div>`)
  return head + rows.join('')
}

/** A version whose shader translator differs from the one the shader cache was last accepted
 * for starts a new shader cache: keep this version, or go back to the one before (when it is
 * kept in the versions folder). The first start records the translator without asking. */
async function checkShaderTranslator(): Promise<void> {
  const now = boot.shaderTranslator
  if (!now || config.shaderTranslator === now) return
  const before = config.shaderTranslatorVersion ?? ''
  if (config.shaderTranslator) {
    await refreshVersions()
    const back = keptVersions?.find(v => v.version === before && !v.current)
    const text = t(
      'Beer v{0} translates shaders differently from v{1}: the next start builds a new shader cache, which takes a while and stutters until it is done.',
      boot.appVersion,
      before || '?',
    )
    if (back) {
      const keep = await confirm(text + '\n\n' + t('Keep v{0}, or go back to v{1} and its shader cache?', boot.appVersion, before), {
        title: t('New shader cache needed'),
        kind: 'warning',
        okLabel: t('Keep'),
        cancelLabel: t('Go back'),
      }).catch(() => true)
      if (!keep) {
        await installVersion(before)
        return
      }
    } else {
      await message(text + '\n\n' + t('To go back, put v{0} in the versions folder and switch to it under More › Beer versions.', before || '?'), {
        title: t('New shader cache needed'),
        kind: 'warning',
      }).catch(() => undefined)
    }
  }
  config.shaderTranslator = now
  config.shaderTranslatorVersion = boot.appVersion
  await saveConfig()
}

/** Settings that are part of the shader cache's key: changing one starts a new shader cache. */
const SHADER_KEY_OPTIONS = new Set<keyof LaunchOptions>(['fastShaderMath', 'consoleParity'])

async function confirmShaderKeyChange(label: string): Promise<boolean> {
  return confirm(
    t(
      'Changing {0} needs a new shader cache: the next start translates the shaders again, which takes a while and stutters until it is done. Changing it back later reuses the cache you have now.',
      label,
    ),
    { title: t('New shader cache needed'), kind: 'warning', okLabel: t('Keep'), cancelLabel: t('Revert') },
  ).catch(() => false)
}

async function switchVersion(version: string): Promise<void> {
  if (updateInstalling) return
  if (isBusyProcess()) {
    setNotice(t('Stop Beer before switching versions.'), true)
    return
  }
  if (runtimeBusy) {
    setNotice(t('Wait for runtime installation to finish before updating.'), true)
    return
  }
  const kept = keptVersions?.find(v => v.version === version)
  const cache =
    kept?.shaderTranslator === boot.shaderTranslator
      ? ''
      : '\n\n' +
        (kept?.shaderTranslator
          ? t('v{0} uses a different shader cache: unless you played it before, its first start translates the shaders again, which takes a while.', version)
          : t('v{0} may use a different shader cache: unless you played it before, its first start may translate the shaders again, which takes a while.', version))
  const ok = await confirm(
    t('Beer restarts as v{0}. The version you have now, your settings and a backup of your saves are kept, so you can switch back here.', version) + cache,
    { title: t('Switch to Beer v{0}?', version), kind: 'warning', okLabel: t('Switch'), cancelLabel: t('Cancel') },
  ).catch(() => false)
  if (!ok) return
  await installVersion(version)
}

async function installVersion(version: string): Promise<void> {
  updateInstalling = true
  updateDismissed = false
  updateProgress = { stage: 'checking', message: 'Starting update…', bytes: 0, total: null }
  updateChrome()
  try {
    await invoke('install_version', { beerExe: config.paths.beerExe, version })
  } catch (error) {
    updateInstalling = false
    updateProgress = undefined
    setNotice(error, true)
    updateChrome()
  }
}

const BACKUP_REASONS: Record<SaveBackup['reason'], string> = {
  import: 'Before an import',
  restore: 'Before a restore',
  manual: 'Backed up by you',
  update: 'Before an update',
}

async function refreshSaveBackups(): Promise<void> {
  saveBackups = config.paths.dataDir
    ? await invoke<SaveBackup[]>('list_save_backups', { dataDir: config.paths.dataDir }).catch(() => [])
    : []
}

/** Game's Save backups row: Back up now, and each backup with Restore. */
function renderSaveBackupsRow(key: string): string {
  const busy = savesBusy !== null || setupBusy !== null || !config.paths.dataDir
  const none = !saveSummary || saveSummary.slots === 0
  const list = saveBackups ?? []
  const desc = saveBackups === null ? t('Looking for save backups…') : list.length ? undefined : t('No save backups yet.')
  const head = customRowHtml(key, `<button type="button" class="btn sm" data-action="saves-backup-now"${busy || none ? ' disabled' : ''}>${icons.upload}<span>${savesBusy === 'backup' ? tx('Backing up…') : tx('Back up now')}</span></button>`,
    { desc })
  const rows = list.slice(0, 10).map(backup => {
    const when = new Date(backup.created * 1000).toLocaleString(getLanguage())
    return `
      <div class="setting-row save-source-row">
        ${rowInfoHtml({ label: `${when} · ${t('Saves: {0}', backup.slots)}`, desc: t(BACKUP_REASONS[backup.reason] ?? BACKUP_REASONS.import), dot: false })}
        <div class="setting-control-cell">
          <button type="button" class="btn sm" data-action="saves-restore" data-backup="${esc(backup.id)}" data-when="${esc(when)}"${busy || backup.slots === 0 ? ' disabled' : ''}>${icons.revert}<span>${tx('Restore')}</span></button>
        </div>
      </div>`
  })
  return head + rows.join('')
}

async function backupSavesNow(): Promise<void> {
  savesBusy = 'backup'
  redrawSaves()
  try {
    setNotice(await invoke<string>('backup_saves', { dataDir: config.paths.dataDir }))
  } catch (error) {
    setNotice(error, true)
  } finally {
    savesBusy = null
    await refreshSaveBackups()
    await refreshSaveSummary()
  }
}

async function restoreSaveBackup(id: string, when: string): Promise<void> {
  const ok = await confirm(t('Your saves go back to the backup from {0}. The saves you have now are kept as a backup.', when), {
    title: t('Restore this save backup?'),
    kind: 'warning',
    okLabel: t('Restore'),
    cancelLabel: t('Cancel'),
  }).catch(() => false)
  if (!ok) return
  savesBusy = 'restore'
  redrawSaves()
  try {
    setNotice(await invoke<string>('restore_save_backup', { dataDir: config.paths.dataDir, id }))
  } catch (error) {
    setNotice(error, true)
  } finally {
    savesBusy = null
    await refreshSaveBackups()
    await refreshSaveSummary()
  }
}
let savesExtra: string | null = null

interface SaveSummary {
  slots: number
  newest: number
}
/** The active saves (story slots and newest time), shown on Home and PC Setup. */
let saveSummary: SaveSummary | null = null
let savesBusy: 'import' | 'export' | 'backup' | 'restore' | null = null

async function refreshSaveSummary(): Promise<void> {
  saveSummary = config.paths.dataDir
    ? await invoke<SaveSummary>('save_summary', { dataDir: config.paths.dataDir }).catch(() => null)
    : null
  redrawSaves()
}

function savesSummaryText(): string {
  if (!saveSummary || saveSummary.slots === 0) return t('No story saves yet. Import a backup or play to make one.')
  const when = new Date(saveSummary.newest * 1000).toLocaleDateString(getLanguage())
  return t('{0} story saves · newest {1}', saveSummary.slots, when)
}

/** Import (a .zip backup) and Export (all saves to one .zip) buttons. */
function saveButtons(): string {
  const busy = savesBusy !== null || setupBusy !== null || !config.paths.dataDir
  const none = !saveSummary || saveSummary.slots === 0
  return `<span class="save-buttons">
      <button type="button" class="btn sm ghost" data-action="saves-open" title="${esc(t('Open the save folder') + (saveFolderPath() ? `: ${saveFolderPath()}` : ''))}"${config.paths.dataDir ? '' : ' disabled'}>${icons.folder}<span>${tx('Open folder')}</span></button>
      <button type="button" class="btn sm ghost" data-action="saves-import-zip" title="${tx('Import saves from a .zip backup')}"${busy ? ' disabled' : ''}>${icons.download}<span>${savesBusy === 'import' ? tx('Importing…') : tx('Import')}</span></button>
      <button type="button" class="btn sm ghost" data-action="saves-export" title="${tx('Export all saves to one .zip file')}"${busy || none ? ' disabled' : ''}>${icons.upload}<span>${savesBusy === 'export' ? tx('Exporting…') : tx('Export')}</span></button>
    </span>`
}

function redrawSaves(): void {
  if (tab === 'Game') drawPageContent()
  else if (tab === 'Play') updateFactsBar()
}

/** Saves found in other installs, for Game's Saves rows. */
async function refreshSaveSources(): Promise<void> {
  if (!config.paths.dataDir) return
  try {
    saveSources = await invoke<SaveSource[]>('find_saves', { dataDir: config.paths.dataDir, extra: savesExtra })
  } catch {
    saveSources = []
  }
  await refreshSaveBackups()
  await refreshSaveSummary()
}

/** Asks where to save, then writes the logs, a PC summary and the game's settings as one .zip to share. */
async function saveLogs(): Promise<void> {
  const now = new Date()
  const pad = (n: number) => String(n).padStart(2, '0')
  const stamp = `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}-${pad(now.getHours())}${pad(now.getMinutes())}`
  const dest = await save({
    title: t('Save logs'),
    defaultPath: `beer-logs-${stamp}.zip`,
    filters: [{ name: t('Logs'), extensions: ['zip'] }],
  })
  if (!dest) return
  try {
    const saved = await invoke<string>('save_logs', { dest, dataDir: config.paths.dataDir || null })
    setNotice(t('Logs saved to {0}. Share this file when you report a problem.', saved))
  } catch (error) {
    setNotice(error, true)
  }
}

async function exportSaves(): Promise<void> {
  const stamp = new Date().toISOString().slice(0, 10)
  const dest = await save({
    title: t('Export saves'),
    defaultPath: `beer-saves-${stamp}.zip`,
    filters: [{ name: t('Save backup'), extensions: ['zip'] }],
  })
  if (!dest) return
  savesBusy = 'export'
  redrawSaves()
  try {
    setNotice(await invoke<string>('export_saves', { dataDir: config.paths.dataDir, dest }))
  } catch (error) {
    setNotice(error, true)
  } finally {
    savesBusy = null
    redrawSaves()
  }
}

async function importSaveArchive(): Promise<void> {
  const chosen = await open({
    title: t('Import saves'),
    multiple: false,
    directory: false,
    filters: [{ name: t('Save backup'), extensions: ['zip'] }],
  })
  if (typeof chosen !== 'string') return
  savesBusy = 'import'
  redrawSaves()
  try {
    setNotice(await invoke<string>('import_save_archive', { archive: chosen, dataDir: config.paths.dataDir }))
  } catch (error) {
    setNotice(error, true)
  } finally {
    savesBusy = null
    await refreshSaveSummary()
  }
}

/** Mirrors `pcsetup::recommended_preset` (Rust): console and texture detail by VRAM. */
function recommendedPreset(): { console: string; texture: string } | null {
  const gb = (hardware?.vramBytes ?? 0) / 2 ** 30
  if (gb <= 0) return null
  if (gb < 7) return { console: 'series-s', texture: '2 levels down' }
  if (gb < 9.5) return { console: 'series-s', texture: '1 level down' }
  if (gb < 11) return { console: 'series-s', texture: 'default' }
  return null
}

async function refreshSetup(): Promise<void> {
  if (setupLoading) return
  setupLoading = true
  if (tab === 'Fix') drawPageContent()
  try {
    const [checks, saves] = await Promise.all([
      invoke<SetupCheck[]>('pc_checks', {
        config,
        console: config.launch.console,
        texture: settingValue('texture_detail'),
      }),
      config.paths.dataDir
        ? invoke<SaveSource[]>('find_saves', { dataDir: config.paths.dataDir, extra: savesExtra })
        : Promise.resolve([] as SaveSource[]),
      refreshSaveSummary(),
      refreshSaveBackups(),
      refreshVersions(),
      refreshShortcut(),
    ])
    setupChecks = checks
    saveSources = saves
  } catch (error) {
    setNotice(error, true)
  } finally {
    setupLoading = false
    if (tab === 'Fix' || tab === 'Game' || tab === 'More') drawPageContent()
    updateFixBadge()
  }
}

/** Fix & update's count: PC checks to look at plus downloads missing. */
function updateFixBadge(): void {
  const badge = el('nav-badge-fix')
  if (!badge) return
  const problems = setupChecks.filter(c => c.status === 'bad' || c.status === 'warn').length
  const missing = runtimesChecked && packages.length ? neededMissingIds().length : 0
  badge.hidden = problems + missing === 0
  badge.textContent = String(problems + missing)
}

async function applySetupFix(id: string): Promise<boolean> {
  setupBusy = id
  if (tab === 'Fix') drawPageContent()
  try {
    if (id === 'preset') {
      const preset = recommendedPreset()
      if (preset) {
        if (config.launch.console !== preset.console) {
          config.launch.console = preset.console
          await saveConfig(t('Console: Series S'))
        }
        if (preset.texture !== 'default' && settingValue('texture_detail') !== preset.texture) {
          saveTitleSetting('texture_detail', preset.texture, t('Texture Detail'))
          await flushSettingWrites(t('Recommended settings'))
        }
      }
      setupResults[id] = t('Recommended settings applied.')
    } else if (id === 'texpack') {
      await locateTexpack()
      setupResults[id] = texpackStatus?.state === 'ok' ? t('texpack.bin verified.') : ''
    } else if (id === 'driver') {
      await invoke<void>('open_link', { name: 'nvidia-driver' })
    } else {
      setupResults[id] = await invoke<string>('pc_fix', { config, id })
      if (id === 'nvprofile') void refreshNvheap()
    }
    return true
  } catch (error) {
    setupResults[id] = String(error)
    return false
  } finally {
    setupBusy = null
  }
}

// Opening links and removing files require an explicit click on their own row.
function isBulkSetupFix(check: SetupCheck): boolean {
  return Boolean(check.fix) && !['gpu', 'driver', 'shaders', 'texpack'].includes(check.id)
}

async function applyAllSetupFixes(): Promise<void> {
  const fixable = setupChecks.filter(isBulkSetupFix)
  const errors: string[] = []
  for (const check of fixable) {
    if (!await applySetupFix(check.id)) errors.push(backendText(setupResults[check.id]))
  }
  await refreshSetup()
  if (errors.length) {
    setNotice(errors.join('\n'), true)
    return
  }
  const reboot = fixable.some(c => c.reboot)
  setNotice(reboot ? t('Recommended fixes applied. Restart Windows so the pagefile / GPU scheduling changes take effect.') : t('Recommended fixes applied.'))
}

function renderSetupRow(check: SetupCheck): string {
  const dot = check.status === 'ok' ? 'ok' : check.status === 'info' ? 'hollow' : 'warn'
  const label = check.status === 'ok' ? t('OK') : check.status === 'bad' ? t('Fix needed') : check.status === 'warn' ? t('Recommended') : t('Info')
  const busy = setupBusy === check.id
  const result = setupResults[check.id]
  const flags = [check.admin ? t('asks for admin') : '', check.reboot ? t('needs a restart') : ''].filter(Boolean).join(' · ')
  return `
    <article class="runtime-row setup-row" data-status="${esc(check.status)}" data-row-key="check:${esc(check.id)}">
      <div class="runtime-info">
        <div class="runtime-title-line">
          <span class="dot ${dot}"></span>
          <h2 class="runtime-title">${tx(check.title)}</h2>
          <span class="runtime-tag setup-tag-${esc(check.status)}">${esc(label)}</span>
        </div>
        <p class="runtime-detail">${esc(backendText(check.detail))}</p>
        ${result ? `<p class="runtime-files-note">${esc(backendText(result))}</p>` : ''}
      </div>
      <div class="runtime-actions">
        ${
          check.fix
            ? `<button type="button" class="btn sm ${check.status === 'bad' ? 'primary' : ''}" data-action="setup-fix" data-fix="${esc(check.id)}"${busy || setupBusy ? ' disabled' : ''} title="${esc(flags)}">
                ${busy ? icons.refresh : icons.check}<span>${esc(busy ? t('Applying…') : t(check.fix))}</span>
              </button>`
            : ''
        }
        ${flags && check.fix ? `<span class="setup-flags">${esc(flags)}</span>` : ''}
      </div>
    </article>`
}

function renderSetup(): string {
  const problems = setupChecks.filter(c => c.status === 'bad' || c.status === 'warn')
  const fixable = setupChecks.filter(isBulkSetupFix)
  const needsAdmin = fixable.some(c => c.admin)
  const list = setupChecks.length
    ? setupChecks.map(renderSetupRow).join('')
    : `<div class="empty-state">${setupLoading ? t('Checking your PC…') : t('Press Recheck to check your PC.')}</div>`
  return `
    <div class="runtimes-stack">
      <section class="runtimes-header-bar">
        <div class="runtimes-summary">
          <div class="runtimes-summary-top">
            <span class="card-title">${tx('PC Setup')}</span>
            <span class="readiness-pill">
              <span class="dot ${problems.length ? 'warn' : setupChecks.length ? 'ok' : 'hollow'}"></span>
              <span>${setupLoading ? t('Checking…') : problems.length ? t('{0} to look at', problems.length) : setupChecks.length ? t('Checks complete') : t('Not checked')}</span>
            </span>
          </div>
          <p class="runtime-detail">${needsAdmin ? tx('Some fixes ask for administrator approval once. ') : ''}${tx('Nothing changes until you press a button.')}</p>
        </div>
        <div class="runtimes-top-actions">
          <button type="button" class="btn sm" data-action="setup-recheck"${setupLoading ? ' disabled' : ''}>${icons.refresh}<span>${tx('Recheck')}</span></button>
          <button type="button" class="btn primary" data-action="setup-apply-all"${!fixable.length || setupBusy || setupLoading ? ' disabled' : ''}>
            ${icons.check}<span>${fixable.length ? t('Apply all recommended ({0})', fixable.length) : t('No automatic fixes')}</span>
          </button>
        </div>
      </section>
      <section class="card" aria-label="${tx('PC checks')}">${list}</section>
    </div>`
}

function selectTab(next: Tab, focus = false): void {
  if (tab !== next) {
    tab = next
    trainerCapture = null
    if (notice && !notice.error) setNotice()
    renderPane()
    const canvas = el('canvas')
    if (canvas) canvas.scrollTop = 0
    if (tab !== 'Fix') void refreshSettings()
    if (tab === 'Fix') {
      if (!runtimeBusy) void refreshRuntimes()
      void refreshSetup()
    }
    if (tab === 'Game') void refreshSaveSources()
  }
  if (focus) el('tab-' + next)?.focus()
}

/* ============================================================================
 * Named Actions
 * ============================================================================ */

async function runAction(name: string, triggerBtn?: HTMLButtonElement): Promise<void> {
  if (name.startsWith('onboard-')) {
    if (triggerBtn) await onboardingAction(name, triggerBtn)
    return
  }
  switch (name) {
    case 'onboarding-open':
      await openOnboarding()
      break
    case 'dismiss-notice':
      setNotice()
      break
    case 'notice-open-setup':
      selectTab('Fix')
      break
    case 'notice-open-graphics':
      selectTab('Graphics')
      break
    case 'hero-play':
    case 'topbar-launch':
      if (process?.active) await stopProcess()
      else await launchProcess('play')
      break
    case 'stop-process':
      await stopProcess()
      break
    case 'texpack-locate':
      await locateTexpack()
      break
    case 'saves-open':
      await openSaveFolder()
      break
    case 'screenshots-open':
      await openScreenshotFolder()
      break
    case 'linux-pick':
      if (triggerBtn?.dataset.linuxKey) await pickLinuxPath(triggerBtn.dataset.linuxKey as LinuxPathKey)
      break
    case 'saves-copy-path': {
      const path = saveFolderPath()
      if (!path) break
      await navigator.clipboard.writeText(path)
      setNotice(t('Copied save folder path.'))
      break
    }
    case 'truekeys-install':
      await changeTruekeys('install')
      break
    case 'open-licenses':
      try {
        await invoke<void>('open_licenses')
      } catch (error) {
        setNotice(error, true)
      }
      break
    case 'trainer-restore':
      if (await enableTrainer()) setNotice(t('Trainer menu files are in place.'))
      break
    case 'trainer-key-cancel':
      stopTrainerCapture()
      break
    case 'truekeys-uninstall':
      await changeTruekeys('uninstall')
      break
    case 'nvheap-set':
      await setNvheap()
      break
    case 'nvheap-check':
      await refreshNvheap()
      break
    case 'go-tab':
      selectTab((triggerBtn?.dataset.go ?? 'Play') as Tab)
      break
    case 'saves-export':
      await exportSaves()
      break
    case 'recommended':
      await applyRecommended()
      break
    case 'shortcut-add':
      await addShortcut(false)
      break
    case 'shortcut-icon':
      await addShortcut(true)
      break
    case 'saves-import-zip':
      await importSaveArchive()
      break
    case 'saves-backup-now':
      await backupSavesNow()
      break
    case 'version-switch':
      if (triggerBtn?.dataset.version) await switchVersion(triggerBtn.dataset.version)
      break
    case 'saves-restore':
      if (triggerBtn?.dataset.backup) await restoreSaveBackup(triggerBtn.dataset.backup, triggerBtn.dataset.when ?? '')
      break
    case 'rail-status':
      if (process?.active || process?.failed) {
        moreTab = 'log'
        if (tab === 'More') drawPageContent()
        else selectTab('More')
      } else selectTab('Play')
      break
    case 'open-palette':
      setPaletteOpen(!paletteOpen)
      break
    case 'close-palette':
      setPaletteOpen(false)
      break
    case 'win-min':
      await getCurrentWindow().minimize()
      break
    case 'win-max':
      await getCurrentWindow().toggleMaximize()
      await syncWindowMaxState()
      break
    case 'win-close':
      await getCurrentWindow().close()
      break
    case 'palette-reset': {
      const activePreset = detectActivePreset(config.theme)
      const custom = hasCustomTokenOverrides(config.theme)
      config.theme = custom ? buildThemeForPreset(activePreset) : buildThemeForPreset('beer')
      applyThemeToDocument(config.theme)
      drawPaletteDrawer()
      updatePaletteTrigger()
      await saveConfig()
      break
    }
    case 'palette-copy': {
      const css = formatCssTokensSnippet(config.theme)
      await navigator.clipboard.writeText(css)
      if (triggerBtn) {
        const prev = triggerBtn.innerHTML
        triggerBtn.innerHTML = `${icons.check}<span>${tx('Copied')}</span>`
        window.clearTimeout(copyFeedbackTimer)
        copyFeedbackTimer = window.setTimeout(() => {
          triggerBtn.innerHTML = prev
        }, 1600)
      }
      break
    }
    case 'apply-best-preset':
      applyBestPreset()
      break
    case 'install-dlss-fg': {
      const stack = dlssFgStackState()
      const toInstall = stack.missingIds.length ? stack.missingIds : ['streamline', 'mfg']
      await installRuntimeIds(toInstall)
      if (isNvidiaGpu()) {
        applyBestPreset()
      }
      break
    }
    case 'reload-settings':
      await refreshSettings(true)
      break
    case 'reload-bindings':
      capturingBind = null
      await refreshBindings(true)
      break
    case 'reset-tab':
      if (resettablePage()) await resetActivePage()
      break
    case 'refresh-runtimes':
      await refreshRuntimes()
      break
    case 'copy-runtime-dir': {
      const dir = beerRootDir()
      if (!dir) break
      await navigator.clipboard.writeText(dir)
      setNotice(t('Copied runtime directory path.'))
      break
    }
    case 'toggle-autoscroll': {
      autoScroll = !autoScroll
      if (triggerBtn) triggerBtn.setAttribute('aria-pressed', String(autoScroll))
      if (autoScroll) {
        const output = el('log-console')
        if (output) output.scrollTop = output.scrollHeight
        const jump = el('jump-latest')
        if (jump) jump.hidden = true
      }
      break
    }
    case 'jump-latest': {
      autoScroll = true
      const toggleBtn = el('toggle-autoscroll')
      if (toggleBtn) toggleBtn.setAttribute('aria-pressed', 'true')
      const output = el('log-console')
      if (output) output.scrollTop = output.scrollHeight
      const jump = el('jump-latest')
      if (jump) jump.hidden = true
      break
    }
    case 'copy-logs': {
      const visible = filteredLogs()
      if (!visible.length) break
      await navigator.clipboard.writeText(visible.map(formatPlainLog).join(''))
      if (triggerBtn) {
        const prev = triggerBtn.innerHTML
        triggerBtn.innerHTML = `${icons.check}<span>${tx('Copied')}</span>`
        window.setTimeout(() => {
          triggerBtn.innerHTML = prev
        }, 1400)
      }
      break
    }
    case 'clear-logs':
      logLines = []
      updateConsoleFilterCounts()
      appendConsoleLines([], true)
      setNotice()
      break
    case 'open-logs':
      await invoke<void>('open_logs')
      break
    case 'save-logs':
      await saveLogs()
      break
    case 'open-link':
      await invoke<void>('open_link', { name: triggerBtn?.dataset.link ?? '' })
      break
    case 'setup-recheck':
      setupResults = {}
      await refreshSetup()
      break
    case 'setup-pagefile':
      if (setupChecks.some(c => c.id === 'pagefile' && c.fix)) {
        const ok = await applySetupFix('pagefile')
        await refreshSetup()
        setNotice(setupResults.pagefile, !ok)
      }
      break
    case 'setup-fix': {
      const id = triggerBtn?.dataset.fix ?? ''
      if (id) {
        await applySetupFix(id)
        await refreshSetup()
      }
      break
    }
    case 'setup-apply-all':
      await applyAllSetupFixes()
      break
    case 'saves-browse': {
      const chosen = await open({ title: t('Select the folder of your other install'), directory: true, multiple: false })
      if (typeof chosen === 'string') {
        savesExtra = chosen
        await refreshSaveSources()
        if (!(saveSources ?? []).some(source => source.chosen)) setNotice(t('No saves found in that folder (looked for data\\7952987A\\saves).'), true)
      }
      break
    }
    case 'saves-import': {
      const source = triggerBtn?.dataset.source ?? ''
      if (source && config.paths.dataDir) {
        setupBusy = 'saves'
        drawPageContent()
        try {
          setupResults['saves:' + source] = await invoke<string>('import_saves', { source, dataDir: config.paths.dataDir })
        } catch (error) {
          setupResults['saves:' + source] = String(error)
        } finally {
          setupBusy = null
          await refreshSaveSummary()
          drawPageContent()
        }
      }
      break
    }
    case 'check-update':
      await checkForUpdates(true)
      break
    case 'install-update':
      await installUpdate()
      break
    case 'dismiss-update':
      updateDismissed = true
      drawUpdateUi()
      break
  }
}

/* ============================================================================
 * Auto-updater (GitHub releases)
 * ============================================================================ */

function drawUpdateUi(): void {
  const version = boot?.appVersion || '0.2.0'
  const railBtn = el<HTMLButtonElement>('rail-update-btn')
  if (railBtn) {
    railBtn.disabled = updateChecking || updateInstalling
    railBtn.classList.toggle('has-update', Boolean(updateInfo?.updateAvailable))
    if (updateInstalling) {
      railBtn.innerHTML = `<span class="dot live"></span><span class="rail-update-label">${tx('Updating…')}</span>`
    } else if (updateChecking) {
      railBtn.innerHTML = `<span class="rail-update-ver">v${esc(version)}</span><span class="rail-update-label">${tx('Checking…')}</span>`
    } else if (updateInfo?.updateAvailable) {
      railBtn.innerHTML = `<span class="dot live"></span><span class="rail-update-label">${tx('Update v{0}', updateInfo.latestVersion)}</span>`
      railBtn.title = t('Beer v{0} is available — click to install', updateInfo.latestVersion)
    } else {
      // No update check: Beer comes from where it was shared, not from a public page.
      railBtn.disabled = true
      railBtn.innerHTML = `<span class="rail-update-ver">v${esc(version)}</span>`
      railBtn.title = `Beer v${version}`
    }
  }

  const banner = el('update-banner')
  if (!banner) return
  const show = updateInstalling || (Boolean(updateInfo?.updateAvailable) && !updateDismissed)
  banner.hidden = !show
  if (!show) return

  if (updateInstalling) {
    const p = updateProgress
    const msg = p?.message ? backendText(p.message) : t('Preparing update…')
    const hasTotal = p?.total != null && p.total > 0
    const pct = hasTotal ? Math.min(100, Math.round((p!.bytes / p!.total!) * 100)) : null
    const detail =
      p?.stage === 'downloading' && hasTotal
        ? `${formatBytes(p.bytes)} / ${formatBytes(p.total!)} (${pct}%)`
        : p?.stage === 'downloading' && p.bytes > 0
          ? formatBytes(p.bytes)
          : ''
    banner.innerHTML = `
      <div class="update-banner-head">
        <div class="update-banner-copy">
          <strong>${esc(msg)}</strong>
          ${detail ? `<small>${esc(detail)}</small>` : ''}
        </div>
      </div>
      <div class="update-banner-track${pct == null ? ' indeterminate' : ''}">
        <div class="update-banner-fill" style="width:${pct ?? 35}%"></div>
      </div>`
    return
  }

  if (updateInfo?.updateAvailable) {
    const sizeText = updateInfo.assetSize ? ` · ${formatBytes(updateInfo.assetSize)}` : ''
    const busy = isBusyProcess() || runtimeBusy
    banner.innerHTML = `
      <div class="update-banner-head">
        <div class="update-banner-copy">
          <strong>${tx('Beer v{0} is available', updateInfo.latestVersion)}</strong>
          <small>${tx('Installed v{0}{1} · Verified with SHA-256 from {2}', updateInfo.currentVersion, sizeText, updateInfo.source ?? 'GitHub')}</small>
        </div>
        <div class="update-banner-actions">
          <button type="button" class="btn sm ghost" data-action="dismiss-update">${tx('Later')}</button>
          <button type="button" class="btn sm primary" data-action="install-update"${busy ? ' disabled' : ''}>
            <span>${tx('Update & Restart')}</span>
          </button>
        </div>
      </div>`
  }
}

async function checkForUpdates(manual: boolean): Promise<void> {
  if (updateChecking || updateInstalling) return
  if (manual && updateInfo?.updateAvailable && updateDismissed) {
    updateDismissed = false
    drawUpdateUi()
    return
  }
  updateChecking = true
  drawUpdateUi()
  try {
    const info = await invoke<UpdateInfo>('check_update')
    updateInfo = info
    if (info.updateAvailable) {
      updateDismissed = false
    } else if (manual) {
      setNotice(t('Beer v{0} is up to date.', info.currentVersion))
    }
  } catch (error) {
    if (manual) setNotice(error, true)
  } finally {
    updateChecking = false
    drawUpdateUi()
  }
}

async function installUpdate(): Promise<void> {
  if (updateInstalling) return
  if (isBusyProcess()) {
    setNotice(t('Stop Beer before installing an update.'), true)
    return
  }
  if (runtimeBusy) {
    setNotice(t('Wait for runtime installation to finish before updating.'), true)
    return
  }
  updateInstalling = true
  updateDismissed = false
  updateProgress = { stage: 'checking', message: 'Starting update…', bytes: 0, total: null }
  updateChrome()
  try {
    await invoke<UpdateInfo>('install_update', { beerExe: config.paths.beerExe })
  } catch (error) {
    updateInstalling = false
    updateProgress = undefined
    setNotice(error, true)
    updateChrome()
  }
}

/* ============================================================================
 * Event Delegation & Keyboard Navigation
 * ============================================================================ */

function closeHelp(): void {
  for (const wrap of document.querySelectorAll<HTMLElement>('.help-wrap.is-open')) {
    wrap.classList.remove('is-open')
    wrap.querySelector('[data-help-toggle]')?.setAttribute('aria-expanded', 'false')
  }
}

function wireEvents(): void {
  app.addEventListener('click', async event => {
    const target = event.target as HTMLElement

    if (target.id === 'drawer-backdrop') {
      setPaletteOpen(false)
      return
    }
    if (!target.closest('.help-wrap')) closeHelp()
    if (!target.closest('.finder')) closeFinder(false)

    const button = target.closest<HTMLButtonElement>('button')
    if (!button) return

    try {
      if (button.dataset.uiScale) {
        writeUiScale(button.dataset.uiScale)
        for (const b of document.querySelectorAll<HTMLButtonElement>('[data-ui-scale]')) {
          b.setAttribute('aria-pressed', String(b.dataset.uiScale === button.dataset.uiScale))
        }
        await applyUiScale()
        return
      } else if (button.dataset.kbCancel) {
        capturingBind = null
        drawPageContent()
        return
      } else if (button.dataset.kbBindEsc) {
        commitCapturedKey('Esc')
        return
      } else if (button.dataset.kbCapture) {
        const action = button.dataset.kbCapture
        const index = button.dataset.kbIndex !== undefined ? Number.parseInt(button.dataset.kbIndex, 10) : null
        capturingBind = { action, index: Number.isNaN(index as number) ? null : index }
        drawPageContent()
        return
      } else if (button.dataset.kbRemove && button.dataset.kbIndex !== undefined && bindingsState) {
        const action = button.dataset.kbRemove
        const idx = Number.parseInt(button.dataset.kbIndex, 10)
        const list = [...(bindingsState.keys[action] ?? [])]
        if (idx >= 0 && idx < list.length) {
          list.splice(idx, 1)
          bindingsState.keys[action] = list
          drawPageContent()
          void persistBindings(t('Keybind removed'))
        }
        return
      } else if (button.dataset.kbSprint && bindingsState) {
        bindingsState.sprintMode = button.dataset.kbSprint as SprintMode
        drawPageContent()
        void persistBindings(t('Sprint mode saved'))
        return
      } else if (button.dataset.kbKeystyle && bindingsState) {
        bindingsState.keyStyle = button.dataset.kbKeystyle === 'simple' ? 'simple' : 'smart'
        capturingBind = null
        drawPageContent()
        void persistBindings(t('Key style saved'))
        return
      } else if (button.dataset.kbPrompts && bindingsState) {
        bindingsState.prompts = button.dataset.kbPrompts as PromptStyle
        drawPageContent()
        void persistBindings(t('Button prompts saved'))
        return
      } else if (button.dataset.kbAutocenter && bindingsState) {
        bindingsState.vehicleAutoCenter = button.dataset.kbAutocenter as AutoCenterMode
        drawPageContent()
        void persistBindings(t('Vehicle auto-center saved'))
        return
      } else if (button.dataset.helpToggle) {
        const wrap = button.closest<HTMLElement>('.help-wrap')
        const open = !wrap?.classList.contains('is-open')
        closeHelp()
        if (wrap && open) {
          wrap.classList.add('is-open')
          button.setAttribute('aria-expanded', 'true')
        }
        return
      } else if (button.dataset.trainerKey) {
        startTrainerCapture(button.dataset.trainerKey as 'trainerMenuKey' | 'trainerListKey')
      } else if (button.dataset.goRow) {
        closeFinder()
        goToRow(button.dataset.goRow)
      } else if (button.dataset.tab) {
        capturingBind = null
        selectTab(button.dataset.tab as Tab)
      } else if (button.dataset.moreTab) {
        capturingBind = null
        moreTab = button.dataset.moreTab as MoreTab
        drawPageContent()
        const canvas = el('canvas')
        if (canvas) canvas.scrollTop = 0
      } else if (button.dataset.action) {
        await runAction(button.dataset.action, button)
      } else if (button.dataset.pick) {
        await pickPath(button.dataset.pick as keyof Paths | 'mfgUnlocker')
      } else if (button.dataset.clearPath) {
        await changePath(button.dataset.clearPath as keyof Paths | 'mfgUnlocker', '')
      } else if (button.dataset.process) {
        await launchProcess(button.dataset.process as ProcessKind)
      } else if (button.dataset.runtime) {
        await runRuntimeAction(button.dataset.runtime, button.dataset.package)
      } else if (button.dataset.openRuntimeFolder !== undefined) {
        await openRuntimeFolderDialog(button.dataset.openRuntimeFolder)
      } else if (button.dataset.segKind && button.dataset.segKey && button.dataset.segValue !== undefined) {
        const kind = button.dataset.segKind
        const key = button.dataset.segKey
        const val = button.dataset.segValue
        if (kind === 'setting') {
          saveTitleSetting(key, val)
          refreshSettingsViewPreservingFocus()
        } else {
          setLaunchOptionValue(key as keyof LaunchOptions, val)
        }
      } else if (button.dataset.revertKind && button.dataset.revertKey) {
        const kind = button.dataset.revertKind
        const key = button.dataset.revertKey
        if (kind === 'setting') {
          saveTitleSetting(key, beerDefault(key))
          refreshSettingsViewPreservingFocus()
        } else if (kind === 'trainer') {
          void saveTrainerKey(key as 'trainerMenuKey' | 'trainerListKey', key === 'trainerMenuKey' ? 'U' : 'H')
        } else if (kind === 'kb' && bindingsState && key in bindingDefaults) {
          Object.assign(bindingsState, { [key]: bindingDefaults[key as keyof typeof bindingDefaults] })
          drawPageContent()
          void persistBindings(t('Saved'))
        } else if (kind === 'key' && bindingsState) {
          bindingsState.keys[key] = [...(defaultKeys[key] ?? [])]
          drawPageContent()
          void persistBindings(t('Keybind saved'))
        } else if (key === 'mfgUnlocker') {
          await changePath('mfgUnlocker', '')
        } else if (key !== 'input') {
          const defVal = boot.defaultLaunch[key as keyof LaunchOptions]
          setLaunchOptionValue(key as keyof LaunchOptions, defVal)
        }
      } else if (button.dataset.logFilter) {
        logFilter = button.dataset.logFilter as LogFilter
        for (const b of document.querySelectorAll<HTMLButtonElement>('[data-log-filter]')) {
          b.setAttribute('aria-pressed', String(b.dataset.logFilter === logFilter))
        }
        appendConsoleLines(logLines, true)
      } else if (button.dataset.preset) {
        const nextPreset = button.dataset.preset as PresetId
        config.theme = buildThemeForPreset(nextPreset)
        applyThemeToDocument(config.theme)
        drawPaletteDrawer()
        updatePaletteTrigger()
        await saveConfig()
      }
    } catch (error) {
      setNotice(error, true)
    }
  })

  app.addEventListener('change', event => {
    const target = event.target as HTMLInputElement | HTMLSelectElement
    if (target.dataset.themePreset && target.value) {
      config.theme = buildThemeForPreset(target.value as PresetId)
      applyThemeToDocument(config.theme)
      drawPaletteDrawer()
      updatePaletteTrigger()
      drawPageContent()
      void saveConfig()
    } else if (target.dataset.launcherLanguage) {
      void changeLanguage(target.value, target.id).catch(error => setNotice(error, true))
    } else if (target.dataset.linuxRunner) {
      void changeLinuxRunner({ runner: target.value === 'wine' ? 'wine' : '' }, 'Runner')
    } else if (target.dataset.linuxPath) {
      const field = target.dataset.linuxPath as LinuxPathKey
      const change: Partial<LinuxRunner> = {}
      change[field] = target.value.trim()
      void changeLinuxRunner(change, CUSTOM_ROWS.get('linux:' + field)?.label ?? field)
    } else if (target.dataset.path) {
      void changePath(target.dataset.path as keyof Paths | 'mfgUnlocker', target.value.trim())
    } else if (target.dataset.setting) {
      saveTitleSetting(target.dataset.setting, target.value)
      refreshSettingsViewPreservingFocus()
    } else if (target.dataset.option) {
      handleLaunchInput(target, target.dataset.option as keyof LaunchOptions)
    } else if (target.dataset.kbBool && bindingsState) {
      const key = target.dataset.kbBool as
        | 'nativeAim'
        | 'invertY'
        | 'menuMouse'
        | 'keyboardDriving'
        | 'nativeActions'
        | 'wheelWeaponSwitch'
        | 'wheelZoom'
      bindingsState[key] = (target as HTMLInputElement).checked
      void persistBindings(t('Saved'))
    } else if (target.dataset.kbNum && bindingsState) {
      const key = target.dataset.kbNum as 'aimSensitivity' | 'sensitivity'
      const parsed = Number.parseFloat(target.value)
      if (Number.isFinite(parsed) && parsed > 0) {
        bindingsState[key] =
          key === 'aimSensitivity'
            ? Math.min(0.05, Math.max(0.00005, parsed))
            : Math.min(5, Math.max(0.005, parsed))
        drawPageContent()
        void persistBindings(t('Sensitivity saved'))
      } else {
        target.value = String(bindingsState[key])
      }
    } else if (target.dataset.swatchHex) {
      const token = target.dataset.swatchHex
      if (!isValidHex(target.value)) {
        const resolved = resolveEffectiveTokens(config.theme)
        target.value = resolved[token]
        target.removeAttribute('aria-invalid')
      }
    }
  })

  app.addEventListener('input', event => {
    const target = event.target as HTMLInputElement

    if (target.id === 'finder-input') {
      finder = { query: target.value, hits: searchRows(target.value), active: 0 }
      drawFinder()
    } else if (target.dataset.slider) {
      const key = target.dataset.slider
      const idx = Number.parseInt(target.value, 10)
      if (key === 'upscaler_sharpening') {
        const steps = ['off', '0.1', '0.2', '0.3', '0.4', '0.5', '0.6', '0.7', '0.8', '0.9', '1']
        saveTitleSetting(key, steps[idx] ?? 'default', undefined, 180)
        syncSliderInPlace(key)
      } else if (key === 'gamma') {
        saveTitleSetting(key, String(idx), undefined, 180)
        syncSliderInPlace(key)
      }
    } else if (target.dataset.kbRange && bindingsState) {
      const key = target.dataset.kbRange as 'aimSensitivity' | 'sensitivity'
      const parsed = Number.parseFloat(target.value)
      if (Number.isFinite(parsed) && parsed > 0) {
        bindingsState[key] = parsed
        const min = Number.parseFloat(target.min)
        const max = Number.parseFloat(target.max)
        const pct = Math.max(0, Math.min(100, ((parsed - min) / (max - min)) * 100))
        target.style.setProperty('--fill', `${pct}%`)
        const numInput = document.querySelector<HTMLInputElement>(`input[data-kb-num="${key}"]`)
        if (numInput) numInput.value = String(parsed)
        scheduleBindingsSave(t('Sensitivity saved'))
      }
    } else if (target.dataset.swatchPicker) {
      const key = target.dataset.swatchPicker
      const isCore = CORE_TOKEN_KEYS.includes(key as (typeof CORE_TOKEN_KEYS)[number])
      applyTokenColorChange(key, target.value, isCore)
    } else if (target.dataset.kbBool && bindingsState) {
      const key = target.dataset.kbBool as
        | 'nativeAim'
        | 'invertY'
        | 'menuMouse'
        | 'keyboardDriving'
        | 'nativeActions'
        | 'wheelWeaponSwitch'
        | 'wheelZoom'
      bindingsState[key] = (target as HTMLInputElement).checked
      void persistBindings(t('Saved'))
    } else if (target.dataset.swatchHex) {
      const key = target.dataset.swatchHex
      if (isValidHex(target.value)) {
        const isCore = CORE_TOKEN_KEYS.includes(key as (typeof CORE_TOKEN_KEYS)[number])
        applyTokenColorChange(key, target.value, isCore)
      } else {
        target.setAttribute('aria-invalid', 'true')
      }
    }
  })

  app.addEventListener(
    'toggle',
    event => {
      const target = event.target as HTMLElement
      if (target.id === 'palette-tokens-disclosure') {
        tokensOpen = (target as HTMLDetailsElement).open
      } else if (target.id === 'advanced-disclosure') {
        rawOpen = (target as HTMLDetailsElement).open
      } else if (target.dataset.group) {
        if ((target as HTMLDetailsElement).open) openGroups.add(target.dataset.group)
        else openGroups.delete(target.dataset.group)
      }
    },
    true,
  )

  document.addEventListener(
    'keydown',
    event => {
      if (trainerCapture) {
        event.preventDefault()
        event.stopPropagation()
        if (event.key === 'Escape') stopTrainerCapture()
        else {
          const token = domKeyToToken(event)
          if (token) commitTrainerKey(token)
        }
        return
      }
      if (capturingBind) {
        event.preventDefault()
        event.stopPropagation()
        if (event.key === 'Escape') {
          capturingBind = null
          drawPageContent()
          return
        }
        const token = domKeyToToken(event)
        if (token) commitCapturedKey(token)
        return
      }
      if (event.key === 'Escape' && paletteOpen) {
        event.preventDefault()
        setPaletteOpen(false)
        return
      }

    if ((event.ctrlKey || event.metaKey) && (event.key.toLowerCase() === 'k' || event.key.toLowerCase() === 'f')) {
      event.preventDefault()
      const input = el<HTMLInputElement>('finder-input')
      input?.focus()
      input?.select()
      return
    }

    if (event.target instanceof HTMLElement && event.target.id === 'finder-input') {
      const count = finder.hits.length
      if (event.key === 'ArrowDown' && count) {
        finder.active = (finder.active + 1) % count
        drawFinder()
      } else if (event.key === 'ArrowUp' && count) {
        finder.active = (finder.active + count - 1) % count
        drawFinder()
      } else if (event.key === 'Enter' && count) {
        const row = finder.hits[finder.active].row
        closeFinder()
        ;(event.target as HTMLInputElement).blur()
        goToRow(row)
      } else if (event.key === 'Escape') {
        closeFinder()
      } else {
        return
      }
      event.preventDefault()
      return
    }

    if (event.key === 'Escape' && document.querySelector('.help-wrap.is-open')) {
      closeHelp()
      return
    }

    if (!(event.target instanceof HTMLElement) || !event.target.closest('.rail-nav[role="tablist"]')) return
    const tabIds = TABS.map(t => t.id)
    const index = tabIds.indexOf(tab)
    switch (event.key) {
      case 'ArrowUp':
      case 'ArrowLeft':
        selectTab(tabIds[(index + tabIds.length - 1) % tabIds.length], true)
        break
      case 'ArrowDown':
      case 'ArrowRight':
        selectTab(tabIds[(index + 1) % tabIds.length], true)
        break
      case 'Home':
        selectTab(tabIds[0], true)
        break
      case 'End':
        selectTab(tabIds[tabIds.length - 1], true)
        break
      default:
        return
    }
    event.preventDefault()
  }, true)

  document.addEventListener(
    'mousedown',
    event => {
      if (!capturingBind) return
      const target = event.target as HTMLElement | null
      if (target?.closest('[data-kb-cancel], [data-kb-bind-esc]')) return
      event.preventDefault()
      event.stopPropagation()
      const token = mouseButtonToToken(event.button)
      if (token) commitCapturedKey(token)
    },
    true,
  )

  document.addEventListener(
    'contextmenu',
    event => {
      if (capturingBind) {
        event.preventDefault()
      }
    },
    true,
  )

  document.addEventListener(
    'wheel',
    event => {
      if (!capturingBind || event.deltaY === 0) return
      event.preventDefault()
      event.stopPropagation()
      commitCapturedKey(event.deltaY < 0 ? 'WheelUp' : 'WheelDown')
    },
    { capture: true, passive: false },
  )

  window.addEventListener('focus', () => {
    void refreshSettings()
  })

  window.setInterval(() => {
    if (!document.hidden && tab !== 'Fix' && !isLogOpen()) {
      void refreshSettings()
    }
  }, 2500)

  window.setInterval(() => {
    if (!process?.active || !telemetry.startedAt) return
    updateTopbarLiveChip()
    updateHeroLiveReadout()
    updateShaderDrawer()
    const statusText = el('rail-status-text')
    if (statusText && process.kind === 'play') {
      statusText.textContent = t('Running · {0}', formatDuration(Date.now() - telemetry.startedAt))
    }
  }, 1000)
}

/* ============================================================================
 * Shell Bootstrap
 * ============================================================================ */

/* ============================================================================
 * UI Scale: the whole page zooms with the window (like a console launcher), so a
 * maximized window on a big screen gets bigger type and controls instead of empty
 * space. Design size 1040x700 = 100 %. A fixed scale can be picked in Appearance.
 * ============================================================================ */

const UI_SCALE_KEY = 'beer.uiScale'
const UI_SCALE_CHOICES: [string, string][] = [
  ['auto', 'Auto'],
  ['0.9', '90%'],
  ['1', '100%'],
  ['1.15', '115%'],
  ['1.3', '130%'],
]
let appliedZoom = 0

function readUiScale(): string {
  try {
    const value = localStorage.getItem(UI_SCALE_KEY)
    return value && UI_SCALE_CHOICES.some(([v]) => v === value) ? value : 'auto'
  } catch {
    return 'auto'
  }
}

function writeUiScale(value: string): void {
  try {
    localStorage.setItem(UI_SCALE_KEY, value)
  } catch {
    // storage unavailable: the choice lasts for this session only
  }
}

async function autoUiZoom(): Promise<number> {
  try {
    const win = getCurrentWindow()
    const [size, factor] = await Promise.all([win.innerSize(), win.scaleFactor()])
    const fit = Math.min(size.width / factor / 1040, size.height / factor / 700)
    return Math.min(1.5, Math.max(0.85, Math.round(fit * 20) / 20))
  } catch {
    return 1
  }
}

async function applyUiScale(): Promise<void> {
  const pref = readUiScale()
  const zoom = pref === 'auto' ? await autoUiZoom() : Number(pref)
  if (!Number.isFinite(zoom) || Math.abs(zoom - appliedZoom) < 0.001) return
  appliedZoom = zoom
  try {
    await getCurrentWebview().setZoom(zoom)
  } catch {
    // outside Tauri (vite dev in a browser): CSS zoom is close enough
    document.documentElement.style.zoom = String(zoom)
  }
}

function renderUiScaleControl(): string {
  const current = readUiScale()
  return `<div class="segmented" role="radiogroup" aria-label="${tx('Interface size')}">${UI_SCALE_CHOICES.map(
    ([value, label]) =>
      `<button type="button" class="seg-btn" data-ui-scale="${value}" aria-pressed="${value === current}">${tx(label)}</button>`,
  ).join('')}</div>`
}

async function syncWindowMaxState(): Promise<void> {
  try {
    const maximized = await getCurrentWindow().isMaximized()
    const frame = el('app-frame')
    if (frame) frame.classList.toggle('is-maximized', maximized)
    const btn = el<HTMLButtonElement>('win-max-btn')
    if (btn) {
      btn.innerHTML = maximized ? icons.winRestore : icons.winMax
      btn.setAttribute('aria-label', maximized ? t('Restore window') : t('Maximize window'))
      btn.title = maximized ? t('Restore') : t('Maximize')
    }
  } catch {
    // Ignore when running outside Tauri window context
  }
}

function mountShell(): void {
  const version = boot?.appVersion ?? ''
  app.innerHTML = `
    <div class="app-frame" id="app-frame">
      <div class="titlebar" data-tauri-drag-region>
        <div class="brand" data-tauri-drag-region aria-label="Beer">
          <span class="brand-mark" data-tauri-drag-region>${icons.mug}</span>
          <span class="brand-name" data-tauri-drag-region>Beer</span>
        </div>
        <label class="title-lang" title="${tx('Language')}">
          ${icons.globe}
          <select id="title-language" data-launcher-language="1" aria-label="${tx('Language')}">
            ${LAUNCHER_LANGUAGES.map(([code, label]) => `<option value="${esc(code)}"${config.language === code ? ' selected' : ''}>${esc(code === 'auto' ? t(label) : label)}</option>`).join('')}
          </select>
          <span class="title-lang-chevron">${icons.chevron}</span>
        </label>
        <div class="win-controls" aria-label="${tx('Window controls')}">
          <button type="button" class="win-btn" data-action="win-min" title="${tx('Minimize')}" aria-label="${tx('Minimize window')}">${icons.winMin}</button>
          <button type="button" class="win-btn" id="win-max-btn" data-action="win-max" title="${tx('Maximize')}" aria-label="${tx('Maximize window')}">${icons.winMax}</button>
          <button type="button" class="win-btn close" data-action="win-close" title="${tx('Close')}" aria-label="${tx('Close window')}">${icons.winClose}</button>
        </div>
      </div>

      <div class="shell">
        <aside class="rail" aria-label="${tx('Launcher navigation')}">
          <div class="finder" role="search">
            <span class="search-icon">${icons.search}</span>
            <input type="search" class="input finder-input" id="finder-input" placeholder="${tx('Search settings…')}"
              aria-label="${tx('Search all settings')}" autocomplete="off" spellcheck="false"
              role="combobox" aria-autocomplete="list" aria-controls="finder-list" aria-expanded="false">
            <div class="finder-list" id="finder-list" role="listbox" aria-label="${tx('Search all settings')}" hidden></div>
          </div>
          <nav class="rail-nav" role="tablist" aria-orientation="vertical" aria-label="${tx('Primary views')}">
            ${TABS.map(
              item => `
              <button type="button" class="nav-item" id="tab-${item.id}" role="tab"
                data-tab="${item.id}" aria-controls="pane" aria-selected="${item.id === tab}">
                ${item.icon}
                <span class="nav-label">${tx(item.label)}</span>
                <span class="nav-meta">
                  ${item.id === 'Fix' ? '<span class="nav-pill" id="nav-badge-fix" hidden>0</span>' : ''}
                  ${item.id === 'More' ? '<span class="dot live" id="nav-dot-console" hidden></span>' : ''}
                </span>
              </button>`,
            ).join('')}
          </nav>
          <div class="rail-footer">
            <button type="button" class="rail-update-btn" id="rail-update-btn" title="Beer v${esc(version)}" disabled>
              <span class="rail-update-ver">v${esc(version)}</span>
            </button>
          </div>
        </aside>

        <div class="workspace">
          <main class="canvas" id="canvas">
            <div class="canvas-inner">
              <header class="page-head">
                <h1 class="page-title" id="topbar-title">${tx('Home')}</h1>
                <p class="page-meta" id="topbar-meta"></p>
              </header>
              <div class="update-banner" id="update-banner" role="region" aria-label="${tx('Beer update')}" hidden></div>
              <div class="notice" id="notice" role="status" hidden></div>
              <div id="pane" role="tabpanel"></div>
            </div>
          </main>
        </div>
      </div>

      <footer class="actionbar">
        <button type="button" class="foot-status" data-action="rail-status" title="${tx('Show details')}">
          <span class="dot" id="rail-status-dot"></span>
          <span class="rail-status-text" id="rail-status-text" aria-live="polite">${tx('Initializing…')}</span>
          <span class="live-chip" id="topbar-live-chip" hidden>
            <span class="dot live"></span>
            <span class="live-chip-label" id="topbar-live-label"></span>
          </span>
        </button>
        <button type="button" class="btn text" data-process="shaders" title="${tx('Translate and cache the game\'s shaders ahead of play')}">
          ${icons.shaders}<span>${tx('Prepare Shaders')}</span>
        </button>
        <button type="button" class="btn primary btn-launch" id="topbar-launch" data-action="topbar-launch">
          ${icons.play}<span>${tx('Play')}</span>
        </button>
      </footer>
    </div>

    <div class="drawer-backdrop" id="drawer-backdrop"></div>
    <aside class="palette-drawer" id="palette-drawer" role="dialog" aria-label="${tx('Palette Studio')}" aria-hidden="true">
      <div class="drawer-head">
        <span class="drawer-head-title">${icons.palette}<span>${tx('Palette Studio')}</span></span>
        <button type="button" class="btn sm icon-only ghost" data-action="close-palette" aria-label="${tx('Close Palette Studio')}">${icons.close}</button>
      </div>
      <div class="drawer-body" id="palette-drawer-body"></div>
      <div class="drawer-foot">
        <button type="button" class="btn sm" id="palette-reset-btn" data-action="palette-reset">${tx('Reset')}</button>
        <button type="button" class="btn sm primary" data-action="palette-copy">${icons.copy}<span>${tx('Copy CSS Tokens')}</span></button>
      </div>
    </aside>`
}

async function changeLanguage(value: string, from = 'launcher-language'): Promise<void> {
  const scroll = el('canvas')?.scrollTop ?? 0
  const preference = await setLanguage(value, boot.systemLanguage)
  if (!preference) return
  config.language = preference
  saveFlashText = ''
  if (notice && !notice.error) notice = undefined
  paletteOpen = false
  mountShell()
  renderPane()
  drawOnboarding()
  renderNotice()
  updateFixBadge()
  void syncWindowMaxState()
  const canvas = el('canvas')
  if (canvas) canvas.scrollTop = scroll
  el(from)?.focus({ preventScroll: true })
  void saveConfig().catch(() => { /* saveConfig already reports errors. */ })
}

/* First-run onboarding (0.12): shown over the launcher until it is done, for a new install
 * and for a config from before it. Your PC (card, processor, memory, the display to play on,
 * the game's drive), your target (output, base frame rate, frame generation), the setup steps
 * the PC still needs (Home's checklist), then every change with its estimated gain or loss.
 * "Keep my settings" goes through the setup steps only. */
interface OnboardingState {
  step: number
  keep: boolean
  displays: Display[]
  display: string
  drive: DriveKind | null
  resolution: string
  /** 'series-s' or 'series-x'; empty: Beer's pick for the card. */
  console: string
  targetFps: number
  frameGeneration: boolean | null
  picked: Recommendation | null
  effects: Effect[]
  busy: boolean
}

let onboarding: OnboardingState | null = null

function onboardSteps(): string[] {
  return [t('Welcome'), t('Your PC'), t('Your target'), t('Setup'), t('Changes')]
}

function onboardingReturning(): boolean {
  return !!config.launch.input || Object.keys(values).length > 0
}

async function openOnboarding(settingsLoaded: Promise<unknown> = Promise.resolve()): Promise<void> {
  onboarding = {
    step: 0,
    keep: false,
    displays: [],
    display: config.launch.display ?? '',
    drive: null,
    resolution: '',
    console: '',
    targetFps: config.launch.targetFps || 30,
    frameGeneration: null,
    picked: null,
    effects: [],
    busy: true,
  }
  drawOnboarding()
  try {
    await settingsLoaded
    const [displays, effects, found] = await Promise.all([
      invoke<Display[]>('display_list').catch(() => [] as Display[]),
      invoke<Effect[]>('recommendation_effects').catch(() => [] as Effect[]),
      hardware ? Promise.resolve(hardware) : invoke<Hardware>('hardware_info'),
    ])
    hardware = found
    if (!onboarding) return
    onboarding.displays = displays
    onboarding.effects = effects
    if (!displays.some(d => d.device === onboarding?.display)) onboarding.display = (displays.find(d => d.primary) ?? displays[0])?.device ?? ''
    if (config.paths.gameDir) {
      onboarding.drive = await invoke<DriveKind>('drive_kind', { path: config.paths.gameDir }).catch(() => 'unknown' as DriveKind)
    }
  } catch (error) {
    closeOnboarding(true, error)
    return
  }
  if (onboarding) onboarding.busy = false
  drawOnboarding()
}

/** Ends the onboarding: as done, or (`failed`) with the launcher as before and a notice. */
function closeOnboarding(failed = false, error?: unknown): void {
  onboarding = null
  el('onboarding')?.remove()
  if (failed) {
    // Not shown again at every start: "Set up again" on Home runs it once more.
    setNotice(t('The setup could not finish; the launcher opens as before. {0}', String(error ?? '')), true)
    if ((config.onboarded ?? 0) < boot.onboardingRevision) {
      config.onboarded = boot.onboardingRevision
      void saveConfig().catch(() => undefined)
    }
  }
  renderPane()
}

function onboardDisplay(): Display | undefined {
  return onboarding?.displays.find(d => d.device === onboarding?.display)
}

function onboardMonitor(): [number, number] | null {
  const display = onboardDisplay()
  return display ? [display.width, display.height] : (hardware?.monitor ?? null)
}

/** The outputs offered for the display: the game's sizes of its shape that fit it, largest first. */
function onboardResolutions(): string[] {
  const monitor = onboardMonitor()
  const sizes = (definitions.get('resolution')?.choices ?? []).filter(c => /^\d+x\d+$/.test(c))
  if (!monitor) return sizes.slice(0, 4)
  const shape = monitor[0] / monitor[1]
  return sizes
    .map(c => c.split('x').map(Number) as [number, number])
    .filter(([w, h]) => w <= monitor[0] && h <= monitor[1] && Math.abs(w / h - shape) < 0.05)
    .sort((a, b) => b[0] * b[1] - a[0] * a[1])
    .slice(0, 4)
    .map(([w, h]) => `${w}x${h}`)
}

function onboardChoices(): RecommendChoices {
  const o = onboarding
  const choices: RecommendChoices = {}
  if (!o) return choices
  const monitor = onboardMonitor()
  if (monitor) choices.monitor = monitor
  if (o.resolution) choices.resolution = o.resolution
  if (o.console) choices.console = o.console
  choices.targetFps = o.targetFps
  if (o.frameGeneration !== null) choices.frameGeneration = o.frameGeneration
  else if (o.step >= 2) choices.frameGeneration = (hardware?.vramBytes ?? 0) >= 7 * 2 ** 30
  return choices
}

function effectOf(key: string, value: string | undefined): Effect | undefined {
  return onboarding?.effects.find(e => e.key === key && e.value === (value ?? 'default'))
}

/** The estimated change in base fps and video memory from `from` to `to` of `key`, in words. */
function effectText(key: string, from: string | undefined, to: string): string {
  const a = effectOf(key, from)
  const b = effectOf(key, to)
  if (!a || !b) return ''
  const fps = Math.round(((100 + b.fpsPercent) / (100 + a.fpsPercent) - 1) * 100)
  const vram = b.vramMb - a.vramMb
  const parts: string[] = []
  if (fps > 0) parts.push(t('about +{0}% fps', fps))
  else if (fps < 0) parts.push(t('about −{0}% fps', -fps))
  if (vram <= -100) parts.push(t('about {0} GB less video memory', (-vram / 1024).toFixed(1)))
  else if (vram >= 100) parts.push(t('about {0} GB more video memory', (vram / 1024).toFixed(1)))
  return parts.join(' · ') || t('no fps change')
}

function onboardPick(field: string, value: string): string {
  return `data-action="onboard-pick" data-field="${esc(field)}" data-value="${esc(value)}"`
}

function onboardSegment(field: string, current: string, options: [string, string][]): string {
  return `<div class="segmented onboard-seg">${options
    .map(([value, label]) => `<button type="button" class="seg-btn" aria-pressed="${value === current}" ${onboardPick(field, value)}>${esc(label)}</button>`)
    .join('')}</div>`
}

function onboardBody(o: OnboardingState): string {
  if (o.busy) return `<p class="onboard-lead">${tx('Looking at this PC…')}</p>`
  switch (o.step) {
    case 0: {
      const returning = onboardingReturning()
      return `
        <h1 class="onboard-title">${tx('Set up Beer for this PC')}</h1>
        <p class="onboard-lead">${tx('A few questions about your PC and how you like to play. Beer then sets the game up for it and shows what each change gains or costs before anything is changed.')}</p>
        ${returning ? `<p class="onboard-note">${tx('Your settings stay as they are unless you apply the changes at the end. A copy of your files is kept first.')}</p>` : ''}
        <div class="onboard-actions">
          <button type="button" class="btn primary" data-action="onboard-next">${icons.spark}<span>${tx('Set up for this PC')}</span></button>
          ${returning ? `<button type="button" class="btn ghost" data-action="onboard-keep">${tx('Keep my settings')}</button>` : ''}
        </div>`
    }
    case 1: {
      const gb = (bytes: number | null | undefined) => (bytes ? Math.round(bytes / 2 ** 30) : 0)
      const display = onboardDisplay()
      const rows: [string, string][] = [
        [t('Graphics card'), `${hardware?.gpu ?? t('Unknown')}${gb(hardware?.vramBytes) ? ` · ${gb(hardware?.vramBytes)} GB` : ''}`],
        [t('Processor'), t('{0} threads', hardware?.logicalCores ?? 0)],
        [t('Memory'), gb(hardware?.ramBytes) ? `${gb(hardware?.ramBytes)} GB` : t('Unknown')],
      ]
      const driveText: Record<DriveKind, string> = {
        nvme: t('NVMe drive'),
        ssd: t('SSD'),
        hdd: t('Hard drive'),
        unknown: t('Unknown'),
      }
      const vram = gb(hardware?.vramBytes)
      return `
        <h1 class="onboard-title">${tx('Your PC')}</h1>
        <dl class="onboard-facts">${rows.map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(v)}</dd>`).join('')}
          <dt>${tx('Game drive')}</dt><dd>${esc(o.drive ? driveText[o.drive] : config.paths.gameDir ? t('Checking…') : t('Choose the game folder in Setup.'))}</dd>
        </dl>
        ${o.drive === 'hdd' ? `<p class="onboard-warn">${tx('The game is on a hard drive: expect long loading and stutter while driving. Moving it to an SSD or NVMe drive is strongly recommended.')}</p>` : ''}
        ${vram && vram < 7 ? `<p class="onboard-note">${tx('A 6 GB card: Beer keeps textures lower and turns off what needs memory the card does not have.')}</p>` : ''}
        ${o.displays.length > 1 ? `
          <h2 class="onboard-sub">${tx('The display you play on')}</h2>
          ${onboardSegment('display', o.display, o.displays.map((d, i) => [d.device, `${i + 1} · ${d.width}×${d.height}${d.hz ? ` · ${d.hz} Hz` : ''}${d.primary ? ` · ${t('primary')}` : ''}`]))}`
          : display ? `<p class="onboard-note">${esc(t('Display: {0}', `${display.width}×${display.height}${display.hz ? ` · ${display.hz} Hz` : ''}`))}</p>` : ''}`
    }
    case 2: {
      const sizes = onboardResolutions()
      const resolution = o.resolution || o.picked?.resolution || sizes[0] || ''
      const vram = hardware?.vramBytes ? hardware.vramBytes / 2 ** 30 : 0
      const fg = o.frameGeneration ?? vram >= 7
      const consoleProfile = o.console || o.picked?.console || 'series-s'
      return `
        <h1 class="onboard-title">${tx('Your target')}</h1>
        <h2 class="onboard-sub">${tx('Output resolution')}</h2>
        ${sizes.length ? onboardSegment('resolution', resolution, sizes.map(s => [s, resolutionLabel(s)])) : ''}
        <h2 class="onboard-sub">${tx('Console Profile')}</h2>
        ${onboardSegment('console', consoleProfile, [['series-s', 'Series S'], ['series-x', 'Series X']])}
        <p class="onboard-note">${tx('Series X has more detail and needs about 12 GB of video memory. Beer picks the one your card can hold.')}</p>
        ${consoleProfile === 'series-x' && vram && vram < 11.5 ? `<p class="onboard-warn">${tx('Series X on a card under 12 GB can run out of video memory: expect stutter.')}</p>` : ''}
        <h2 class="onboard-sub">${tx('Base frame rate to hold')}</h2>
        ${onboardSegment('targetFps', String(o.targetFps), [['30', '30 fps'], ['40', '40 fps'], ['60', '60 fps']])}
        <p class="onboard-note">${tx('Before frame generation. Higher needs a faster card: Beer lowers DLSS first, then Ray Reconstruction, to hold it.')}</p>
        <h2 class="onboard-sub">${tx('Frame generation')}</h2>
        ${onboardSegment('frameGeneration', fg ? 'on' : 'off', [['on', t('On (2x)')], ['off', t('Off')]])}
        <p class="onboard-note">${tx('Shows about twice the frames. The game still reacts at the base rate, a little later; it costs about 8% of the base fps and 0.4 GB of video memory.')}</p>
        ${fg && vram && vram < 7 ? `<p class="onboard-warn">${tx('On a 6 GB card frame generation can run out of video memory: expect stutter.')}</p>` : ''}`
    }
    case 3:
      return `
        <h1 class="onboard-title">${tx('Setup')}</h1>
        <p class="onboard-lead">${tx('What Beer needs before the first start. Each step only shows what this PC still lacks; the NVIDIA step asks for administrator approval once.')}</p>
        <section class="home-checklist onboard-checklist" id="onboard-checklist">${renderChecklistInner()}</section>
        <p class="onboard-note">${tx('Anything left can be finished later on Home.')}</p>`
    default:
      return onboardSummary(o)
  }
}

function onboardSummary(o: OnboardingState): string {
  const picked = o.picked
  if (o.keep || !picked) {
    return `
      <h1 class="onboard-title">${tx('All set')}</h1>
      <p class="onboard-lead">${tx('Your settings stay as they are. Recommended on Home applies the setup for this PC whenever you want it.')}</p>`
  }
  const rows: string[] = []
  const label = (key: string) => t(definitions.get(key)?.label ?? key)
  const show = (value: string | undefined) => (value === undefined || value === 'default' ? t('Default') : formatChoiceLabel(value))
  for (const [key, to] of Object.entries(picked.settings)) {
    const from = values[key]
    if ((from ?? 'default') === to || (from === undefined && to === 'default')) continue
    const effect = effectText(key, from, to)
    rows.push(`<li><strong>${esc(label(key))}</strong><span>${esc(show(from))} → ${esc(show(to))}</span><small>${esc(effect)}</small></li>`)
  }
  if (config.launch.resolution !== picked.resolution) {
    rows.push(`<li><strong>${tx('Output resolution')}</strong><span>${esc(resolutionLabel(config.launch.resolution))} → ${esc(resolutionLabel(picked.resolution))}</span><small></small></li>`)
  }
  // Beer picks Series S or X by the card (more detail needs about 12 GB): shown, never silent.
  if (config.launch.console !== picked.console) {
    const consoleName = (value: string) => (value === 'series-x' ? 'Series X' : 'Series S')
    rows.push(`<li><strong>${tx('Console Profile')}</strong><span>${esc(consoleName(config.launch.console))} → ${esc(consoleName(picked.console))}</span><small></small></li>`)
  }
  // The texture cache follows the card's memory: shown when it changes.
  if ((config.launch.keptMipsMb ?? null) !== (picked.keptMipsMb ?? null)) {
    const cache = (mb: number | null | undefined) => (mb ? `${mb} MiB` : t('Auto'))
    rows.push(`<li><strong>${tx('Texture cache')}</strong><span>${esc(cache(config.launch.keptMipsMb))} → ${esc(cache(picked.keptMipsMb))}</span><small></small></li>`)
  }
  const display = onboardDisplay()
  if (o.displays.length > 1 && display && (config.launch.display ?? '') !== o.display) {
    rows.push(`<li><strong>${tx('The display you play on')}</strong><span>${esc(`${display.width}×${display.height}${display.primary ? ` · ${t('primary')}` : ''}`)}</span><small></small></li>`)
  }
  const below = picked.baseFps < o.targetFps
  return `
    <h1 class="onboard-title">${tx('Changes')}</h1>
    <p class="onboard-lead">${esc(t('For {0}', picked.basis))}</p>
    ${picked.experimental.length ? `<p class="onboard-warn">${esc(experimentalNote(picked))}</p>` : ''}
    <p class="onboard-fps${below ? ' is-below' : ''}">${esc(t('Estimated base fps: about {0} (target {1})', picked.baseFps, o.targetFps))}</p>
    ${below ? `<p class="onboard-warn">${tx('Below your target: choose a lower output or turn on frame generation.')}</p>` : ''}
    ${o.drive === 'hdd' ? `<p class="onboard-warn">${tx('The game is on a hard drive: expect long loading and stutter while driving. Moving it to an SSD or NVMe drive is strongly recommended.')}</p>` : ''}
    ${rows.length ? `<ul class="onboard-changes">${rows.join('')}</ul>` : `<p class="onboard-note">${tx('Your settings already match this PC.')}</p>`}
    <p class="onboard-note">${tx('Estimates for a busy part of the city; yours will vary with the weather and the scene.')}</p>`
}

function drawOnboarding(): void {
  const o = onboarding
  if (!o) return
  let host = el('onboarding')
  if (!host) {
    host = document.createElement('div')
    host.id = 'onboarding'
    host.className = 'onboarding'
    host.setAttribute('role', 'dialog')
    host.setAttribute('aria-modal', 'true')
    host.setAttribute('aria-label', t('Set up Beer for this PC'))
    ;(el('app-frame') ?? app).appendChild(host)
  }
  try {
    const steps = onboardSteps()
    const last = o.step >= steps.length - 1
    host.innerHTML = `
      <div class="onboard-card">
        <ol class="onboard-steps">${steps.map((name, i) => `<li class="${i === o.step ? 'is-now' : i < o.step ? 'is-done' : ''}">${esc(name)}</li>`).join('')}</ol>
        <div class="onboard-body">${onboardBody(o)}</div>
        <p class="onboard-notice${notice?.error ? ' error' : ''}" id="onboard-notice" role="status"${notice ? '' : ' hidden'}>${esc(notice ? backendText(notice.text) : '')}</p>
        ${o.step > 0 && !o.busy ? `
        <div class="onboard-nav">
          <button type="button" class="btn ghost" data-action="onboard-back">${tx('Back')}</button>
          ${last
            ? `<button type="button" class="btn primary" data-action="onboard-finish"${o.busy ? ' disabled' : ''}>${icons.check}<span>${o.keep || !o.picked ? tx('Open the launcher') : tx('Apply and open the launcher')}</span></button>`
            : `<button type="button" class="btn primary" data-action="onboard-next">${tx('Next')}${icons.arrowRight}</button>`}
        </div>` : ''}
      </div>`
  } catch (error) {
    closeOnboarding(true, error)
  }
}

async function onboardingAction(action: string, button: HTMLElement): Promise<void> {
  const o = onboarding
  if (!o || o.busy) return
  switch (action) {
    case 'onboard-pick': {
      const field = button.dataset.field ?? ''
      const value = button.dataset.value ?? ''
      if (field === 'display') {
        o.display = value
        o.resolution = ''
      } else if (field === 'resolution') o.resolution = value
      else if (field === 'console') o.console = value
      else if (field === 'targetFps') o.targetFps = Number(value) || 30
      else if (field === 'frameGeneration') o.frameGeneration = value === 'on'
      break
    }
    case 'onboard-keep':
      o.keep = true
      o.step = 3
      break
    case 'onboard-back':
      o.step = o.keep && o.step === 3 ? 0 : Math.max(0, o.step - 1)
      if (o.step === 0) o.keep = false
      break
    case 'onboard-next':
      if (o.step === 2 || (o.step === 3 && !o.keep && !o.picked)) {
        o.busy = true
        drawOnboarding()
        try {
          o.picked = await invoke<Recommendation>('recommended_settings', { choices: onboardChoices() })
        } catch (error) {
          setNotice(error, true)
        } finally {
          o.busy = false
        }
      }
      // A new install picks the game folder in Setup: its drive is known from then on.
      if (o.step === 3 && config.paths.gameDir) {
        o.drive = await invoke<DriveKind>('drive_kind', { path: config.paths.gameDir }).catch(() => o.drive)
      }
      // The output Beer would pick for the display, shown as the default; only one the
      // player picks is passed on, so a higher target can still lower the output. Frame
      // generation starts at the card's default and is always passed on, as shown.
      if (o.step === 1) {
        o.picked = await invoke<Recommendation>('recommended_settings', { choices: onboardChoices() }).catch(() => null)
        if (o.frameGeneration === null && o.picked) o.frameGeneration = o.picked.settings.frame_generation === '2x'
      }
      o.step = Math.min(onboardSteps().length - 1, o.step + 1)
      break
    case 'onboard-finish':
      await finishOnboarding()
      return
  }
  drawOnboarding()
}

async function finishOnboarding(): Promise<void> {
  const o = onboarding
  if (!o) return
  o.busy = true
  drawOnboarding()
  try {
    if (!o.keep && o.picked) {
      if (config.paths.dataDir) await invoke<string[]>('backup_setup', { dataDir: config.paths.dataDir })
      const picked = o.picked
      config.launch.console = picked.console
      config.launch.resolution = picked.resolution
      config.launch.preloadThreads = picked.preloadThreads
      config.launch.dlssPreset = picked.dlssPreset
      config.launch.subrenderWorkers = picked.subrenderWorkers
      config.launch.keptMipsMb = picked.keptMipsMb ?? null
      config.launch.targetFps = o.targetFps
      // Empty: the primary display, wherever it is later.
      config.launch.display = o.displays.length > 1 && !onboardDisplay()?.primary ? o.display : ''
      for (const [key, value] of Object.entries(picked.settings)) {
        if (value === 'default') delete values[key]
        else values[key] = value
        pendingSettingWrites[key] = value
      }
      await flushSettingWrites()
    }
    config.onboarded = boot.onboardingRevision
    await saveConfig()
    closeOnboarding()
    if (!o.keep && o.picked) setNotice(t('Set up for {0}. A copy of your earlier files is kept beside them (.before-setup).', o.picked.basis))
  } catch (error) {
    closeOnboarding(true, error)
  }
}

async function main(): Promise<void> {
  boot = await invoke<Bootstrap>('bootstrap')
  config = boot.config
  await setLanguage(config.language, boot.systemLanguage).catch(() => setLanguage('en', null))
  mountShell()
  watchSegmented(app)
  definitions = new Map(boot.definitions.map(def => [def.key, def]))

  await Promise.all([
    listen<ProcessStatus>('process-status', ({ payload }) => {
      const wasActive = !!process?.active
      process = payload
      if (process.active && !wasActive) resetLiveMetrics(process.kind)
      if (!process.active) {
        stopping = false
        telemetry.startedAt = null
        if (process.failed && process.message) {
          const refined = refineFailureNotice(process.message)
          setNotice(refined.text, true, refined.actions)
        } else {
          setNotice(process.message, process.failed)
        }
        if (process.kind === 'play') void refreshSettings()
        if (process.kind === 'profile') void refreshNvheap()
      }
      updateChrome()
    }),
    listen<LogLine[]>('process-log', ({ payload }) => {
      const ts = formatTimestamp()
      const currentKind = process?.kind
      const stamped: StoredLogLine[] = payload.map(line => {
        ingestLogMetrics(line)
        const looksShader =
          currentKind === 'shaders' ||
          /^(?:PROGRESS |programs\s+\d+|containers\s+\d+|DXIL\s+|replaced\s+\d+)/i.test(line.text.trim())
        return {
          ...line,
          category: looksShader ? 'shaders' : 'game',
          timestamp: ts,
        }
      })
      logLines.push(...stamped)
      if (logLines.length > MAX_LOG_LINES) {
        logLines.splice(0, logLines.length - MAX_LOG_LINES)
      }
      updateConsoleFilterCounts()
      if (isLogOpen()) appendConsoleLines(stamped)
    }),
    listen<RuntimeProgress>('runtime-progress', ({ payload }) => {
      runtimeProgress = payload
      updateTopbarLiveChip()
      if (tab === 'Fix') drawRuntimeProgress()
    }),
    listen<UpdateProgress>('update-progress', ({ payload }) => {
      updateProgress = payload
      drawUpdateUi()
    }),
  ])

  applyThemeToDocument(config.theme)
  wireEvents()
  renderPane()
  // The first-run setup over the launcher until it is done (a new install, or a config from
  // before 0.12); a failure opens the launcher as before.
  const settingsLoaded = refreshSettings().catch(() => undefined)
  if ((config.onboarded ?? 0) < boot.onboardingRevision) {
    void openOnboarding(settingsLoaded).catch(error => closeOnboarding(true, error))
  }
  void syncWindowMaxState()
  void applyUiScale()
  window.addEventListener('resize', () => {
    void syncWindowMaxState()
    void applyUiScale()
  })

  if (boot.notice) {
    setNotice(boot.notice + '\n' + boot.configPath, true)
  }
  void checkShaderTranslator().catch(error => setNotice(error, true))

  void refreshReady()
  void refreshBindings()
  if (config.paths.beerExe) {
    void refreshRuntimes(false)
  }
  drawUpdateUi()
  // The shader cache's daily clean-up, in the background: what it frees goes to the log.
  window.setTimeout(() => {
    if (config.launch.cleanCache) void invoke<string | null>('clean_cache', { config }).catch(() => undefined)
  }, 5000)

  // Setup is on Home's checklist; PC Setup's checks run in the background.
  void refreshSetup()

  void invoke<Hardware>('hardware_info')
    .then(result => {
      hardware = result
      void refreshNvheap()
      if (tab === 'Play') {
        updateFactsBar()
        updateQuickGraphics()
      } else if (tab === 'Graphics') {
        drawPageContent()
      }
      const meta = el('topbar-meta')
      if (meta && tab === 'Play') meta.textContent = getTopbarSubtitle()
    })
    .catch(error => setNotice(error, true))
}

void main().catch(error => {
  if (!el('notice')) mountShell()
  setNotice(error, true)
})
