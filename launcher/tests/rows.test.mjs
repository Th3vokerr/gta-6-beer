import assert from 'node:assert/strict'
import test from 'node:test'
import { bindingDefaults, customRows, defaultKeys, keybindGroups, launchFields, pages, pathFields, rowWords, sections } from '../src/controls.ts'

// Every row the 0.9.0 launcher showed, by id. A row id is a settings.ini key or a launch
// option key, or `path:`, `kb:` (bindings.ini), `key:` (a key binding) or the launcher's own.
const BEFORE = [
  // Settings › Graphics
  'console', 'display_mode', 'hdr', 'resolution', 'ultrawide', 'allowTearing', 'vsync', 'frame_rate',
  'texture_detail', 'gamma', 'perfOverlay', 'perfCorner', 'hidePipelineBanner',
  'motion_blur', 'depth_of_field', 'vignette', 'aim_vignette', 'dark_edges', 'heat_haze',
  'draw_scale', 'crowd_density', 'traffic_density',
  // Settings › Upscaling & Frame Gen
  'upscaler', 'upscaler_mode', 'ray_reconstruction', 'upscaler_sharpening', 'frame_generation',
  'frame_generator', 'useMfgUnlocker', 'reflex',
  // Settings › Keybinds
  'dsTriggers', 'dsTriggerStrength', 'dsLightbar', 'dsHaptics',
  'kb:file', 'kb:nativeAim', 'kb:aimSensitivity', 'kb:sensitivity', 'kb:invertY', 'kb:menuMouse',
  'kb:prompts', 'kb:wheelWeaponSwitch', 'kb:wheelZoom', 'kb:nativeActions', 'kb:keyboardDriving', 'kb:vehicleAutoCenter',
  'kb:sprintMode',
  // Settings › Game
  'launcher:language', 'launcher:uiScale', 'launcher:theme', 'launcher:palette',
  'input', 'trueKeys', 'gameLanguage', 'autoMinimize', 'skipIntro', 'weather', 'weatherVariance',
  'path:gameDir', 'path:beerExe', 'path:dataDir', 'path:cacheDir', 'path:bindings', 'saves:folder', 'nvprofile',
  // Settings › Advanced
  'fastShaderMath', 'dlssPreset', 'dlssInt8', 'upscaler_sharpener', 'asyncCompute', 'lazyPipelines',
  'subrenderWorkers', 'preloadThreads', 'mipBias', 'streamBudget', 'cardBudget', 'keptMipsMb',
  'dstorageCacheGb', 'scaling_mode', 'taa', 'motion_blur_limit', 'motion_blur_scale', 'sync_interval',
  'mfgUnlocker', 'ultimateEdition', 'bonusPack', 'path:shaderReplace', 'raw',
  // PC Setup, Downloads, Console and the sidebar links
  'fix:pc', 'saves:backup', 'saves:other', 'launcher:shortcut', 'fix:downloads', 'log',
  // (Check updates and Releases went with the public release page, 0.11.0.)
  'help:saveLogs',
]

const placed = sections.flatMap(section => section.rows)

test('every 0.9.0 row is still on a page', () => {
  const missing = BEFORE.filter(row => !placed.includes(row))
  assert.deepEqual(missing, [], 'rows no page shows any more')
})

test('every launch option, path, bindings.ini value and key binding has a row', () => {
  const expected = [
    ...launchFields.map(field => field.key),
    ...pathFields.map(field => 'path:' + field.key),
    ...Object.keys(bindingDefaults).map(key => 'kb:' + key),
    ...keybindGroups.flatMap(group => group.actions.map(action => 'key:' + action.key)),
  ]
  assert.deepEqual(expected.filter(row => !placed.includes(row)), [])
})

test('each row is on one page only, and every section is on a page', () => {
  const twice = placed.filter((row, index) => placed.indexOf(row) !== index)
  assert.deepEqual(twice, [])
  const ids = new Set(pages.map(page => page.id))
  assert.deepEqual(sections.filter(section => !ids.has(section.page)).map(section => section.id), [])
})

test('the launcher’s own rows have a name and line, key defaults cover every action', () => {
  const custom = new Set(customRows.map(row => row.key))
  const own = placed.filter(row => /^(kb|saves|fix|launcher|help|trainer):|^(nvprofile|raw|log)$/.test(row))
  assert.deepEqual(own.filter(row => !custom.has(row)), [])
  for (const row of customRows) assert.ok(row.label && row.description, row.key)
  const actions = keybindGroups.flatMap(group => group.actions.map(action => action.key))
  assert.deepEqual(actions.filter(action => !(action in defaultKeys)), [])
})

test('the color filter is the first row of Effects & world', () => {
  const effects = sections.find(section => section.id === 'effects')
  assert.equal(effects.rows[0], 'color_filter')
  assert.equal(placed.filter(row => row === 'color_filter').length, 1)
})

test('search words point at rows that exist', () => {
  assert.deepEqual(Object.keys(rowWords).filter(row => !placed.includes(row)), [])
  for (const word of ['fps', 'ultimate', 'weather', 'keyboard', 'mouse', 'dlss', 'saves', 'trainer']) {
    assert.ok(Object.values(rowWords).some(words => words.includes(word)), word)
  }
})

