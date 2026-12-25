import type { BackendPresetId, PresetId, Theme } from './types'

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
  {
    id: 'paper',
    backendPreset: 'paper',
    name: 'Paper',
    tagline: 'Warm editorial white',
    scheme: 'light',
    tokens: {
      bg: '#f7f6f3',
      'bg-elevated': '#fdfdfc',
      surface: '#efede8',
      'surface-hover': '#e5e2db',
      border: '#dedbd4',
      'border-strong': '#b5b0a6',
      fg: '#141413',
      'fg-muted': '#52504c',
      'fg-subtle': '#827f78',
      accent: '#141413',
      'accent-fg': '#fdfdfc',
      ok: '#3f6b4b',
      warn: '#7e5b20',
      danger: '#943d3d',
    },
  },
  {
    id: 'vice',
    backendPreset: 'vice',
    name: 'Vice',
    tagline: 'Midnight plum & sunset pink',
    scheme: 'dark',
    tokens: {
      bg: '#0b0714',
      'bg-elevated': '#140d21',
      surface: '#1d132e',
      'surface-hover': '#291c40',
      border: '#32224c',
      'border-strong': '#5a3880',
      fg: '#fff6fb',
      'fg-muted': '#c4b1d8',
      'fg-subtle': '#8771a1',
      accent: '#ff4d8d',
      'accent-fg': '#160510',
      ok: '#2ee6c5',
      warn: '#ffb454',
      danger: '#ff5c6c',
    },
  },
  {
    id: 'ocean',
    backendPreset: 'ocean',
    name: 'Ocean',
    tagline: 'Deep navy & neon aqua',
    scheme: 'dark',
    tokens: {
      bg: '#06111a',
      'bg-elevated': '#0b1b29',
      surface: '#112638',
      'surface-hover': '#19354d',
      border: '#1f3f59',
      'border-strong': '#32688f',
      fg: '#eef9ff',
      'fg-muted': '#9dc3d8',
      'fg-subtle': '#6289a1',
      accent: '#18e0d0',
      'accent-fg': '#04151a',
      ok: '#3ef0a8',
      warn: '#ffc266',
      danger: '#ff667a',
    },
  },
  {
    id: 'leonida',
    backendPreset: 'leonida',
    name: 'Leonida',
    tagline: 'Tropical dusk & amber gold',
    scheme: 'dark',
    tokens: {
      bg: '#120a0d',
      'bg-elevated': '#1c1015',
      surface: '#28171e',
      'surface-hover': '#362029',
      border: '#472a36',
      'border-strong': '#754356',
      fg: '#fff5ee',
      'fg-muted': '#d1aeb9',
      'fg-subtle': '#966e7b',
      accent: '#ff9442',
      'accent-fg': '#1a0a04',
      ok: '#34e0b8',
      warn: '#ffd166',
      danger: '#ff4f79',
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

// Saved themes name the engine's palette, whose ids predate Water's.
export function detectActivePreset(theme: Theme): PresetId {
  return PALETTE_PRESETS.find(preset => preset.backendPreset === theme.preset)?.id ?? 'abyss'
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
