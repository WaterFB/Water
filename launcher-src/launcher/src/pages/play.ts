import { backendText } from '../backend-text'
import { defaultUpscalerMode, icons, outputSize } from '../controls'
import { updateFrameMetrics } from '../frameMetrics'
import { activeConsoleProfile, graphicsPresets, matchesPreset, presetHint } from '../graphics-presets'
import { renderPlayProfiles } from '../profiles'
import { currentFit, renderFitHint } from '../vram-fit'
import { depthMark, waterline } from '../depth'
import { getLanguage, listSeparator, t } from '../i18n'
import {
  compactGpuName,
  displayChoice,
  el,
  formatBytes,
  formatDuration,
  formatChoiceLabel,
  isNvidiaGpu,
  replaceContent,
  selectedRuntimes,
  settingValue,
  tx,
} from '../render'
import { playWhenDone, shadersReady } from '../preparation'
import { measuredSpeed, noteRunSpeed, startRunSpeed } from '../run-speed'
import { ShaderStats } from '../shaderStats'
import { state } from '../state'
import { type LogLine, type ProcessKind } from '../types'
import { esc } from '../ui'
import { type Page, views } from '../views'
import { consoleField } from './settings/presets'
import { firstRunPlayHint, firstRunReady, firstRunSubtitle, renderFirstRunSetup, updateFirstRunActions } from './first-run'

function resetLiveMetrics(kind: ProcessKind): void {
  state.telemetry = { startedAt: Date.now(), fps: null, frameMs: null }
  if (kind === 'play') {
    state.shaderResult = undefined
    startRunSpeed()
  }
  if (kind === 'shaders') {
    state.shaderStats = new ShaderStats()
    state.shaderResult = undefined
  }
}

function ingestLogMetrics(line: LogLine): void {
  const text = line.text
  if (state.process?.active && state.process.kind === 'play') {
    updateFrameMetrics(state.telemetry, text)
    noteRunSpeed(text)
  }
  if (state.process?.active && state.process.kind === 'shaders' && state.shaderStats.ingest(text)) updateShaderDrawer()
}

function updateShaderDrawer(): void {
  const result = el('shader-result')
  const summary = el('shader-result-text')
  if (result && summary) {
    result.hidden = !state.shaderResult || !!state.process?.active || (state.firstRunPending && state.shaderResult.interrupted)
    if (state.shaderResult) summary.textContent = state.shaderStats.summary(state.shaderResult.interrupted, t, getLanguage())
  }
  const drawer = el('shader-drawer')
  const show = !!state.process?.active && state.process.kind === 'shaders'
  if (drawer) drawer.hidden = !show
  const limitEl = el('shader-compile-limit')
  if (limitEl) {
    const limit = show ? state.shaderStats.compileLimit : null
    const notice = !limit ? '' : limit.reason === 'commit'
      ? state.boot?.platform?.requiredChecks.includes('setup')
        ? t('Memory is low. Worker limit reduced to {0}.', limit.workers)
        : t('Windows is near its commit limit. Worker limit reduced to {0}.', limit.workers)
      : t('Available RAM is low. Worker limit reduced to {0}.', limit.workers)
    limitEl.hidden = !notice
    if (limitEl.textContent !== notice) limitEl.textContent = notice
  }
  if (!show || !state.process) return

  const msgEl = el('shader-msg')
  const pctEl = el('shader-pct')
  const track = el('shader-track')
  const fill = el('shader-fill')
  const cTrans = el('shader-c-translated')
  const cCached = el('shader-c-cached')
  const cPipes = el('shader-c-pipelines')
  const cElapsed = el('shader-c-elapsed')

  const label = el('shader-counter-label')
  if (label) label.textContent = t(state.shaderStats.label)
  const done = state.process.done ?? state.shaderStats.done
  const total = state.process.total ?? state.shaderStats.total
  const hasDeterminate = done != null && total != null && total > 0
  const pct = hasDeterminate ? Math.min(100, Math.round((Math.min(done, total) / total) * 100)) : null

  if (msgEl) {
    if (hasDeterminate) {
      msgEl.textContent = state.shaderStats.compatibility ? t('Translating shaders in compatibility mode')
        : done >= total ? t('Finishing…') : t('Preparing shaders')
    } else if (!state.process.message || /^preparing shaders$/i.test(state.process.message.trim()) || /^starting/i.test(state.process.message.trim())) {
      msgEl.textContent = state.firstRunPending ? t('Scanning game shader archives…') : t('Scanning game shader archives (~1–2 min on first pass)…')
    } else {
      msgEl.textContent = backendText(state.process.message)
    }
  }

  if (pctEl) pctEl.textContent = pct != null ? `${pct}%` : '…'
  const eta = el('shader-eta')
  if (eta) {
    const elapsed = state.telemetry.startedAt ? Date.now() - state.telemetry.startedAt : 0
    eta.textContent = hasDeterminate && done > 0 && done < total && elapsed > 0
      ? t('About {0} left', formatDuration(Math.ceil(elapsed * (total - done) / done / 1000) * 1000))
      : hasDeterminate && done >= total ? t('Finishing…') : t('Estimating…')
  }
  if (track && fill) {
    if (pct == null) track.removeAttribute('aria-valuenow')
    else track.setAttribute('aria-valuenow', String(pct))
    track.classList.toggle('indeterminate', !hasDeterminate)
    fill.style.width = pct != null ? `${pct}%` : '34%'
  }

  if (cTrans) {
    cTrans.textContent =
      done != null && total != null ? t('{0} / {1}', done.toLocaleString(getLanguage()), total.toLocaleString(getLanguage())) : done != null ? done.toLocaleString(getLanguage()) : '—'
  }
  if (cCached) cCached.textContent = state.shaderStats.cached != null ? state.shaderStats.cached.toLocaleString(getLanguage()) : '—'
  if (cPipes) cPipes.textContent = state.shaderStats.pipelines != null ? state.shaderStats.pipelines.toLocaleString(getLanguage()) : '—'
  if (cElapsed) {
    cElapsed.textContent = state.telemetry.startedAt ? formatDuration(Date.now() - state.telemetry.startedAt) : '00:00'
  }
}

function isPlaying(): boolean {
  return !!state.process?.active && state.process.kind === 'play'
}

function playHeading(): [string, string] {
  if (isPlaying()) return [t('Playing'), t('Changes here apply the next time you start the game. Press F10 in game to change settings now.')]
  if (state.firstRunPending) return [t('Set up Water'), firstRunSubtitle()]
  if (state.process?.active && state.process.kind === 'shaders') {
    return [t('Preparing shaders'), playWhenDone()
      ? t('The game starts when preparation finishes.')
      : t('You can change settings while shaders are prepared.')]
  }
  if (state.process?.crash) {
    return [t('The game closed unexpectedly'), '']
  }
  const gpu = compactGpuName(state.hardware?.gpu)
  const vram = state.hardware?.vramBytes
  const checking = Object.values(state.pathStates).some(path => path.detail === 'Checking…')
  return [firstRunReady() ? t('Ready to play') : checking ? t('Checking…') : firstRunPlayHint(), vram ? t('{0} · {1} VRAM', gpu, formatBytes(vram)) : gpu]
}

function renderFactsBarInner(): string {
  const { recommended, pending, verified } = selectedRuntimes()
  const checked = state.runtimesChecked && !!recommended.length
  const gameProblem = state.pathStates.gameDir.state === 'error' || state.setupChecks.some(check => check.id === 'gamefiles' && check.status === 'bad')
  const preparing = state.process?.active && state.process.kind === 'shaders'
  const ready = shadersReady()
  const fact = (id: string, status: 'ok' | 'warn' | 'idle', label: string, detail: string, action: string, button: string): string => `
    <div class="fact-item ${status}" id="fact-${id}">
      <span class="fact-mark" aria-hidden="true">${status === 'ok' ? icons.check : status === 'warn' ? icons.warn : icons.clock}</span>
      <div><h3>${esc(label)}</h3><p><bdi>${esc(detail)}</bdi></p></div>
      <button type="button" class="btn sm${id === 'shaders' && !ready ? '' : ' ghost'}" id="fact-action-${id}" ${action}
        aria-label="${esc(label)} · ${esc(button)}">${esc(button)}</button>
    </div>`
  return [
    fact('shaders', ready ? 'ok' : 'idle', t('Shaders'),
      preparing ? t('Preparing shaders') : ready ? t('Shaders ready') : t('Not checked'),
      preparing || ready ? 'data-tab="Logs"' : 'data-process="shaders"', preparing || ready ? t('Logs') : t('Prepare shaders')),
    fact('game', gameProblem ? 'warn' : 'ok', t('Game folder'), state.config.paths.gameDir || t('Choose your game folder'),
      'data-jump-settings="launcher" data-focus-path="gameDir"', t('Change')),
    fact('runtimes', !checked ? 'idle' : pending.length ? 'warn' : 'ok', t('Runtimes'),
      checked ? t('{0}/{1} Verified', verified, recommended.length) : t('Not checked'), 'data-tab="Runtimes"', t('Show')),
  ].join('')
}

const lastFacts = new WeakMap<HTMLElement, string>()

function updateFactsBar(): void {
  const title = el('health-title')
  if (title) {
    title.textContent = playHeading()[0]
    el('health-note')!.textContent = shadersReady() ? '' : t('Preparing shaders first reduces stutter in new areas.')
  }
  drawPart('play-facts', renderFactsBarInner)
}

// Redraw a part of Play only when it reads differently, so focus and hover stay put.
function drawPart(id: string, render: () => string): void {
  const host = el(id)
  if (!host) return
  const html = render()
  if (lastFacts.get(host) === html) return
  replaceContent(host, html)
  lastFacts.set(host, html)
}

function renderQuality(): string {
  const presets = graphicsPresets()
  const current = state.settingsLoaded ? presets.find(matchesPreset) : undefined
  const pending = state.hardwarePending || !state.settingsLoaded || state.editingProfile
  const entry = current ?? presets.find(item => item.id === 'balanced')!
  return `<div class="section-head">
      <h2 id="quality-title">${tx('Quality preset')}</h2>
      <button type="button" class="link-btn" data-jump-settings="graphics">${tx('Graphics settings')}${icons.arrowRight}</button>
    </div>
    <div class="depths" role="radiogroup" aria-labelledby="quality-title">${presets.map(item => `
      <button type="button" class="depth" role="radio" id="graphics-${item.id}" data-action="graphics-preset" data-profile="${item.id}"
        aria-checked="${item === current}" tabindex="${item === entry ? 0 : -1}"${pending ? ' disabled' : ''}>
        ${depthMark(item.id)}<span>${tx(item.label)}</span></button>`).join('')}
    </div>
    <p class="section-note">${current ? esc(presetHint(current)) : pending ? tx('Checking…') : tx('Custom')}<br>${esc(graphicsSummary())}</p>`
}

/** The tank: how much of the card these settings are estimated to fill. */
function renderTank(): string {
  const fit = currentFit()
  const speed = measuredSpeed()
  if (!fit.budget_gb) return `<div class="tank-glass" aria-hidden="true"></div>
    <p class="tank-note">${state.hardwarePending || !state.settingsLoaded ? tx('Detecting…') : tx('VRAM') + ' · ' + tx('Not reported')}</p>`
  const full = Math.max(fit.total_vram_gb, fit.budget_gb)
  const used = fit.measured_gb?.[1] ?? fit.estimated_gb
  const level = Math.min(100, 100 * used / full)
  const gb = (value: number) => value.toLocaleString(getLanguage(), { minimumFractionDigits: 1, maximumFractionDigits: 1 })
  const figure = tx('{0} of {1} GB', '\u0000', gb(fit.budget_gb)).replace('\u0000', `<strong>${gb(used)}</strong>`)
  return `<div class="tank-glass ${fit.verdict}" aria-hidden="true" style="--level:${level.toFixed(1)}%;--limit:${(100 * fit.budget_gb / full).toFixed(1)}%">
      <div class="tank-water">${waterline}</div><i class="tank-limit"></i>
    </div>
    <div class="tank-read">
      <p class="tank-figure">${figure}</p>
      <p class="tank-note">${fit.measured_gb ? tx('Peak VRAM in your last run with these settings') : tx('Estimated VRAM for these settings')}</p>
      <p class="tank-note">${speed ? tx('{0} FPS in your last run with these settings, before frame generation', speed.fps.toFixed(0)) : tx('Play for a minute or more to measure FPS on this PC')}</p>
      ${renderFitHint(fit)}
    </div>`
}

function drawPlay(): void {
  if (state.firstRunPending) return updateFirstRunActions()
  const [title, note] = playHeading()
  const heading = el('play-title')
  if (!heading) return
  heading.textContent = title
  el('play-note')!.textContent = note
  drawPart('play-quality', renderQuality)
  drawPart('play-tank', renderTank)
  updateFactsBar()
}

function renderPlay(): string {
  if (state.firstRunPending) return renderFirstRunSetup()
  return `<div class="play-page">
    <div class="play-main">
      <div class="play-head"><h1 id="play-title"></h1><p id="play-note"></p></div>
      <section id="play-quality"></section>
      <section id="play-profiles">${renderPlayProfiles()}</section>
      <section id="play-facts"></section>
    </div>
    <aside class="tank" id="play-tank" aria-label="${tx('Approx. VRAM fit')}"></aside>
  </div>`
}

export function graphicsSummary(): string {
  const profile = activeConsoleProfile()
  const up = settingValue('upscaler')
  const provider = up === 'default' ? (isNvidiaGpu() ? 'dlss' : 'fsr') : up
  const mode = displayChoice('upscaler_mode')
  return [
    t(consoleField.choices!.find(([id]) => id === profile)![1]),
    provider === 'off' ? 'TAAU' :
      formatChoiceLabel(provider) + ' ' + formatChoiceLabel(mode === 'default' ? defaultUpscalerMode(state.config.launch.console) : mode),
    formatChoiceLabel(outputSize(state.config.launch.console, state.config.launch.resolution, state.hardware, state.config.launch.ultrawide)),
  ].join(listSeparator())
}

function updateQuickGraphics(): void {
  if (state.tab === 'Settings') views.drawSettingsTabContent()
  views.updateChrome()
}

export function launchNotices(): string {
  return `
      <section id="crash-card" tabindex="-1" aria-labelledby="crash-title" hidden></section>
      <div class="update-banner" id="update-banner" role="region" aria-label="${tx('Water update')}" hidden></div>
      <div class="callout" id="shader-result" hidden>
        <p class="callout-text" id="shader-result-text" role="status"></p>
        <button type="button" class="btn sm ghost" data-action="dismiss-shader-result">${tx('Dismiss')}</button>
      </div>
      <div class="shader-drawer" id="shader-drawer" aria-label="${tx('Shader preparation')}" hidden>
        <div class="shader-drawer-top">
          <div class="shader-drawer-title">
            <span class="shader-drawer-msg" id="shader-msg">${tx('Starting…')}</span>
          </div>
        </div>
        <p class="callout-text" id="shader-compile-limit" role="status" hidden></p>
        <dl class="shader-counters">
          <div class="shader-counter"><dt id="shader-counter-label">${tx('Processed')}</dt><dd id="shader-c-translated">—</dd></div>
          <div class="shader-counter"><dt>${tx('Cached')}</dt><dd id="shader-c-cached">—</dd></div>
          <div class="shader-counter"><dt>${tx('Pipelines')}</dt><dd id="shader-c-pipelines">—</dd></div>
          <div class="shader-counter"><dt>${tx('Elapsed')}</dt><dd id="shader-c-elapsed">00:00</dd></div>
        </dl>
      </div>

      `
}

const playPage: Page = { render: renderPlay, restoreFocus: true, update: drawPlay }

export {
  ingestLogMetrics,
  playPage,
  resetLiveMetrics,
  updateFactsBar,
  playHeading,
  updateQuickGraphics,
  updateShaderDrawer,
}
