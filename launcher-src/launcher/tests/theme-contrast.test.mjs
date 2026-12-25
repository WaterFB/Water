import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { launcherScript, statements } from './launcher-source.mjs'
import {
  PALETTE_PRESETS, THEME_TOKENS, buildThemeForPreset, detectActivePreset, getPreset,
  hasCustomTokenOverrides, resolveEffectiveTokens,
} from '../src/palette.ts'

const css = file => readFileSync(new URL('../src/' + file, import.meta.url), 'utf8')
const rgb = hex => hex.match(/[a-f0-9]{2}/gi).map(pair => parseInt(pair, 16) / 255)
const mix = (a, b, weight) => a.map((channel, i) => channel * weight + b[i] * (1 - weight))

function luminance(rgb) {
  const [r, g, b] = rgb.map(c => c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4)
  return 0.2126 * r + 0.7152 * g + 0.0722 * b
}

function readable(label, foreground, background) {
  const a = luminance(foreground)
  const b = luminance(background)
  const contrast = (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05)
  assert.ok(contrast >= 4.5, label + ' contrast ' + contrast.toFixed(2))
}

test('both pickers offer seven named presets that count as unmodified', () => {
  assert.deepEqual(PALETTE_PRESETS.map(({ id, name }) => [id, name]), [
    ['abyss', 'Abyss'], ['lagoon', 'Lagoon'], ['twilight', 'Twilight'], ['paper', 'Paper'],
    ['vice', 'Vice'], ['ocean', 'Ocean'], ['leonida', 'Leonida'],
  ])
  for (const { id, tokens, scheme } of PALETTE_PRESETS) {
    const theme = buildThemeForPreset(id)
    assert.deepEqual(theme, { preset: getPreset(id).backendPreset, colors: tokens })
    assert.equal(hasCustomTokenOverrides(theme), false)
    assert.equal(detectActivePreset(theme), id)
    assert.equal(scheme, id === 'paper' ? 'light' : 'dark')
    assert.deepEqual(Object.keys(tokens).sort(), THEME_TOKENS.map(({ key }) => key).sort())
    assert.deepEqual(resolveEffectiveTokens(theme), tokens)
  }
})

test('a saved colour override survives on every palette, and an unknown palette opens Abyss', () => {
  for (const { id, backendPreset, tokens } of PALETTE_PRESETS) {
    const theme = { preset: backendPreset, colors: { accent: '#123456' } }
    assert.equal(detectActivePreset(theme), id)
    assert.equal(hasCustomTokenOverrides(theme), true)
    assert.deepEqual(resolveEffectiveTokens(theme), { ...tokens, accent: '#123456' })
  }
  assert.equal(detectActivePreset({ preset: 'chalk', colors: {} }), 'abyss')
})

test('theme defaults keep descriptions and warnings readable on their actual surfaces', () => {
  const themes = css('theme.css')
  assert.match(css('water.css').split('.profile-note {')[1].split('}')[0], /color: var\(--fg-muted\);/)
  for (const { id, tokens, scheme } of PALETTE_PRESETS) {
    const rules = themes.split(`[data-theme="${id}"] {`)[1].split('}')[0]
    assert.ok(rules.includes(`color-scheme: ${scheme};`), id)
    readable(id + ' accent text', rgb(tokens['accent-fg']), rgb(tokens.accent))
    for (const surface of ['bg', 'bg-elevated', 'surface', 'surface-hover']) {
      for (const text of ['fg', 'fg-muted']) {
        readable(id + ' ' + text + ' on ' + surface, rgb(tokens[text]), rgb(tokens[surface]))
      }
    }
    for (const [key, value] of Object.entries(tokens)) assert.ok(rules.includes(`--${key}: ${value};`), id + ' ' + key)
    const page = mix(rgb(tokens['bg-elevated']), rgb(tokens.surface), 0.82)
    const muted = rgb(tokens['fg-muted'])
    const warn = rgb(tokens.warn)
    readable(id + ' page', muted, page)
    readable(id + ' raised', muted, rgb(tokens.surface))
    readable(id + ' log', warn, rgb(tokens.bg))
    readable(id + ' experimental', warn, mix(warn, page, 0.09))
    // Hovered log rows sit on the surface token.
    readable(id + ' log hover warning', warn, rgb(tokens.surface))
    readable(id + ' log error', rgb(tokens.danger), rgb(tokens.bg))
    readable(id + ' log hover error', rgb(tokens.danger), rgb(tokens.surface))
  }
})

test('theme readout sees the new pressed chip on each transition to and from Custom', () => {
  const handler = statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === 'updatePaletteTrigger')
  const chips = ['ember', 'vice'].map(preset => ({
    dataset: { preset }, pressed: preset === 'ember',
    setAttribute(name, value) { assert.equal(name, 'aria-pressed'); this.pressed = value === 'true' },
  }))
  const captions = []
  const app = {
    config: { theme: { preset: 'ember', custom: true } },
    detectActivePreset: theme => theme.preset, hasCustomTokenOverrides: theme => theme.custom,
    getPreset() {}, resolveEffectiveTokens() {}, el() {}, document: { querySelectorAll: () => chips },
    syncSettingsCounts() { captions.push(chips.find(chip => chip.pressed)?.dataset.preset ?? 'Custom') },
  }
  runInNewContext(launcherScript(handler.getText()), app)
  app.updatePaletteTrigger()
  app.config.theme = { preset: 'vice', custom: false }
  app.updatePaletteTrigger()
  assert.deepEqual(captions, ['Custom', 'vice'])
})
