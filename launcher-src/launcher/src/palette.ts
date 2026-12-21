import type { BackendPresetId, PresetId, Theme, Values } from './types'

export interface ThemeTokenMeta {
  key: string
  label: string
  group: 'core' | 'detail'
}

export interface PalettePreset {
  id: PresetId
  backendPreset: BackendPresetId
  name: string
  tagline: string
  scheme: 'dark' | 'light'
  tokens: Record<string, string>
}

export const THEME_TOKENS: ThemeTokenMeta[] = [
  { key: 'bg', label: 'Base', group: 'core' },
  { key: 'surface', label: 'Surface', group: 'core' },
  { key: 'fg', label: 'Text', group: 'core' },
  { key: 'accent', label: 'Accent', group: 'core' },
  { key: 'bg-elevated', label: 'Panel', group: 'detail' },
  { key: 'surface-hover', label: 'Surface Hover', group: 'detail' },
  { key: 'border', label: 'Hairline', group: 'detail' },
  { key: 'border-strong', label: 'Strong Border', group: 'detail' },
  { key: 'fg-muted', label: 'Muted Text', group: 'detail' },
  { key: 'fg-subtle', label: 'Subtle Text', group: 'detail' },
  { key: 'accent-fg', label: 'Accent Text', group: 'detail' },
  { key: 'ok', label: 'Ready / OK', group: 'detail' },
  { key: 'warn', label: 'Caution', group: 'detail' },
  { key: 'danger', label: 'Error', group: 'detail' },
]

export const CORE_TOKEN_KEYS = ['bg', 'surface', 'fg', 'accent'] as const

// Every Water palette is saved with all of its tokens in `theme.colors`, so
// the same colours reach the in-game overlays through LARP_OVERLAY_THEME.
export const PALETTE_PRESETS: PalettePreset[] = [
  {
    id: 'abyss',
    backendPreset: 'ember',
    name: 'Abyss',
    tagline: 'Deep ocean blue & cyan',
    scheme: 'dark',
    tokens: {
      bg: '#04121f',
      'bg-elevated': '#071c2e',
      surface: '#0b2740',
      'surface-hover': '#11344f',
      border: '#16405f',
      'border-strong': '#2a6585',
      fg: '#e6f7ff',
      'fg-muted': '#8fc0d9',
      'fg-subtle': '#5a8fa9',
      accent: '#3fd0ff',
      'accent-fg': '#04121f',
      ok: '#4ade80',
      warn: '#fbbf24',
      danger: '#f87171',
    },
  },
  {
    id: 'lagoon',
    backendPreset: 'obsidian',
    name: 'Lagoon',
    tagline: 'Shallow turquoise & sea glass',
    scheme: 'dark',
    tokens: {
      bg: '#03171a',
      'bg-elevated': '#052226',
      surface: '#082f35',
      'surface-hover': '#0c3e46',
      border: '#104a54',
      'border-strong': '#1f7180',
      fg: '#e4fbf7',
      'fg-muted': '#86c9c0',
      'fg-subtle': '#549a93',
      accent: '#34e0c4',
      'accent-fg': '#03171a',
      ok: '#6ee7a8',
      warn: '#fbbf24',
      danger: '#f87171',
    },
  },
  {
    id: 'twilight',
    backendPreset: 'zinc',
    name: 'Twilight',
    tagline: 'Violet night tide',
    scheme: 'dark',
    tokens: {
      bg: '#0c0a1c',
      'bg-elevated': '#12102b',
      surface: '#19163c',
      'surface-hover': '#221e4e',
      border: '#2a2559',
      'border-strong': '#443c85',
      fg: '#ece9ff',
      'fg-muted': '#a9a1d6',
      'fg-subtle': '#7a72ad',
      accent: '#8f7bff',
      'accent-fg': '#0c0a1c',
      ok: '#6ee7a8',
      warn: '#fbbf24',
      danger: '#fb7185',
    },
  },
]

const HEX_RE = /^#[\da-f]{6}$/i

export function isValidHex(value: string): boolean {
  return HEX_RE.test(value.trim())
}

export function normalizeHex(value: string): string {
  return value.trim().toLowerCase()
}

export function getPreset(id: PresetId): PalettePreset {
  return PALETTE_PRESETS.find(preset => preset.id === id) ?? PALETTE_PRESETS[0]
}

function matchesPresetColors(colors: Values, preset: PalettePreset): boolean {
  return THEME_TOKENS.every(({ key }) => {
    const actual = colors[key]
    return typeof actual === 'string' && actual.toLowerCase() === preset.tokens[key].toLowerCase()
  })
}

export function detectActivePreset(theme: Theme): PresetId {
  const byColors = PALETTE_PRESETS.find(preset => matchesPresetColors(theme.colors, preset))
  if (byColors) return byColors.id
  const byBackend = PALETTE_PRESETS.find(preset => preset.backendPreset === theme.preset)
  return byBackend ? byBackend.id : 'abyss'
}

export function hasCustomTokenOverrides(theme: Theme): boolean {
  const active = getPreset(detectActivePreset(theme))
  return THEME_TOKENS.some(({ key }) => {
    const actual = theme.colors[key]
    return typeof actual === 'string' && isValidHex(actual) && normalizeHex(actual) !== active.tokens[key].toLowerCase()
  })
}

export function buildThemeForPreset(id: PresetId): Theme {
  const preset = getPreset(id)
  return {
    preset: preset.backendPreset,
    colors: { ...preset.tokens },
  }
}

export function resolveEffectiveTokens(theme: Theme): Record<string, string> {
  const active = detectActivePreset(theme)
  const base = getPreset(active).tokens
  const resolved: Record<string, string> = { ...base }
  for (const { key } of THEME_TOKENS) {
    const override = theme.colors[key]
    if (override && isValidHex(override)) {
      resolved[key] = normalizeHex(override)
    }
  }
  return resolved
}

export function contrastInkForHex(hex: string): string {
  const clean = hex.replace('#', '')
  const r = Number.parseInt(clean.slice(0, 2), 16)
  const g = Number.parseInt(clean.slice(2, 4), 16)
  const b = Number.parseInt(clean.slice(4, 6), 16)
  const luminance = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255
  return luminance > 0.54 ? '#04121f' : '#ffffff'
}

export function applyThemeToDocument(theme: Theme): void {
  const root = document.documentElement
  const active = detectActivePreset(theme)
  root.dataset.theme = active
  const resolved = resolveEffectiveTokens(theme)
  for (const { key } of THEME_TOKENS) {
    const custom = theme.colors[key]
    if (custom && isValidHex(custom)) {
      root.style.setProperty('--' + key, normalizeHex(custom))
    } else {
      root.style.setProperty('--' + key, resolved[key])
    }
  }
}

export function formatCssTokensSnippet(theme: Theme): string {
  const active = getPreset(detectActivePreset(theme))
  const resolved = resolveEffectiveTokens(theme)
  const lines = THEME_TOKENS.map(({ key }) => `  --${key}: ${resolved[key]};`)
  return `/* Water Launcher — ${active.name} Palette */\n:root {\n  color-scheme: ${active.scheme};\n${lines.join('\n')}\n}\n`
}
