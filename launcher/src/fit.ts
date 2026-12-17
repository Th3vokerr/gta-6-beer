import { icons } from './controls'

/**
 * Pill (segmented) controls never break onto a second line. A row's controls get
 * a little over half its width; when its pills do not fit there, the widest pill
 * group is shown as a dropdown instead, then the next, until the controls fit.
 * Picking from a dropdown presses the matching pill, so the pills stay the one
 * source of state and their own click handlers do the work.
 */
const ROWS = '.setting-row, .quick-item'
/** The share of a row its controls may take; the label keeps the rest. */
const CONTROL_SHARE = 0.58

function naturalWidth(el: HTMLElement): number {
  if (getComputedStyle(el).display === 'none') return 0
  return Math.max(el.scrollWidth, el.getBoundingClientRect().width)
}

function controlsWidth(cell: HTMLElement): number {
  const shown = [...cell.children].filter(
    (el): el is HTMLElement => el instanceof HTMLElement && getComputedStyle(el).display !== 'none',
  )
  const gap = Number.parseFloat(getComputedStyle(cell).columnGap) || 0
  return shown.reduce((sum, el) => sum + naturalWidth(el), 0) + gap * Math.max(0, shown.length - 1)
}

/** The dropdown standing in for `seg`, made (or refreshed) from its pills. */
function dropdownFor(seg: HTMLElement): HTMLElement {
  let wrap = seg.nextElementSibling as HTMLElement | null
  if (!wrap?.classList.contains('seg-select-wrap')) {
    wrap = document.createElement('div')
    wrap.className = 'select-wrap seg-select-wrap'
    const select = document.createElement('select')
    select.className = 'select-native seg-select'
    select.addEventListener('change', event => {
      event.stopPropagation()
      const pills = seg.querySelectorAll<HTMLButtonElement>('.seg-btn')
      pills[select.selectedIndex]?.click()
    })
    const chevron = document.createElement('span')
    chevron.className = 'select-chevron'
    chevron.innerHTML = icons.chevron
    wrap.append(select, chevron)
    seg.after(wrap)
  }
  const select = wrap.querySelector('select')!
  const pills = [...seg.querySelectorAll<HTMLButtonElement>('.seg-btn')]
  select.setAttribute('aria-label', seg.getAttribute('aria-label') ?? '')
  select.replaceChildren(
    ...pills.map(pill => {
      const option = document.createElement('option')
      option.textContent = pill.textContent?.trim() ?? ''
      option.selected = pill.getAttribute('aria-pressed') === 'true'
      option.disabled = pill.disabled
      return option
    }),
  )
  select.disabled = pills.every(pill => pill.disabled)
  return wrap
}

function fitRow(row: HTMLElement): void {
  const groups = [...row.querySelectorAll<HTMLElement>('.segmented')].filter(seg => seg.querySelector('.seg-btn'))
  if (!groups.length || row.clientWidth === 0) return
  for (const seg of groups) seg.classList.remove('is-dropdown')
  const cell = groups[0].parentElement as HTMLElement
  const budget = row.clientWidth * CONTROL_SHARE
  const widestFirst = [...groups].sort((a, b) => b.scrollWidth - a.scrollWidth)
  for (const seg of widestFirst) {
    if (controlsWidth(cell) <= budget) break
    dropdownFor(seg)
    seg.classList.add('is-dropdown')
  }
  // A dropdown kept from an earlier fit follows its pills' current state.
  for (const seg of groups) if (seg.classList.contains('is-dropdown')) dropdownFor(seg)
}

/** Tab strips scroll sideways instead of wrapping; keep the open tab in view. */
function revealSelectedTabs(root: ParentNode): void {
  root.querySelectorAll<HTMLElement>('.underline-tabs').forEach(strip => {
    const tab = strip.querySelector<HTMLElement>('[aria-selected="true"]')
    if (!tab || strip.scrollWidth <= strip.clientWidth) return
    const box = strip.getBoundingClientRect()
    const at = tab.getBoundingClientRect()
    if (at.right > box.right) strip.scrollLeft += at.right - box.right + 8
    else if (at.left < box.left) strip.scrollLeft -= box.left - at.left + 8
  })
}

export function fitSegmented(root: ParentNode): void {
  revealSelectedTabs(root)
  const rows = new Set<HTMLElement>()
  root.querySelectorAll<HTMLElement>('.segmented').forEach(seg => {
    const row = seg.closest<HTMLElement>(ROWS)
    if (row) rows.add(row)
  })
  rows.forEach(fitRow)
}

/** Fits every pill group under `root` now and whenever it re-renders or resizes. */
export function watchSegmented(root: HTMLElement): void {
  let queued = false
  const mutations = new MutationObserver(() => schedule())
  const run = (): void => {
    queued = false
    fitSegmented(root)
    // The dropdowns made above are not a re-render to react to.
    mutations.takeRecords()
  }
  function schedule(): void {
    if (queued) return
    queued = true
    requestAnimationFrame(run)
  }
  mutations.observe(root, { childList: true, subtree: true })
  new ResizeObserver(() => schedule()).observe(root)
  schedule()
}
