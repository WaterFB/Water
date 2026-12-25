import type { Hardware, Values } from './types'

// What the presets change for the PC they are picked on. A preset asks here when
// it is chosen; nothing here touches a saved profile.
//
// Speeds are rough, from general game benchmarks, with an RTX 3060 as 1. They
// only decide how far a preset may go up, and a card that is not listed gets
// the plain preset. Nobody measured these cards in Water.
const speeds: Record<string, number> = {
  'rtx 2060': 0.8, 'rtx 2060 super': 0.95, 'rtx 2070': 0.95, 'rtx 2070 super': 1.1, 'rtx 2080': 1.15, 'rtx 2080 super': 1.25, 'rtx 2080 ti': 1.4,
  'rtx 3050': 0.7, 'rtx 3060': 1, 'rtx 3060 ti': 1.3, 'rtx 3070': 1.5, 'rtx 3070 ti': 1.6, 'rtx 3080': 2, 'rtx 3080 ti': 2.2, 'rtx 3090': 2.3, 'rtx 3090 ti': 2.5,
  'rtx 4050': 0.95, 'rtx 4060': 1.15, 'rtx 4060 ti': 1.35, 'rtx 4070': 1.9, 'rtx 4070 super': 2.2, 'rtx 4070 ti': 2.35, 'rtx 4070 ti super': 2.5,
  'rtx 4080': 3, 'rtx 4080 super': 3, 'rtx 4090': 4,
  'rtx 5050': 0.95, 'rtx 5060': 1.35, 'rtx 5060 ti': 1.6, 'rtx 5070': 2.3, 'rtx 5070 ti': 2.9, 'rtx 5080': 3.4, 'rtx 5090': 5,
  'rx 6600': 0.95, 'rx 6600 xt': 1.1, 'rx 6650 xt': 1.15, 'rx 6700 xt': 1.4, 'rx 6750 xt': 1.5, 'rx 6800': 1.7, 'rx 6800 xt': 2, 'rx 6900 xt': 2.15, 'rx 6950 xt': 2.3,
  'rx 7600': 1.1, 'rx 7600 xt': 1.15, 'rx 7700 xt': 1.7, 'rx 7800 xt': 2.05, 'rx 7900 gre': 2.2, 'rx 7900 xt': 2.7, 'rx 7900 xtx': 3.1,
  'rx 9060 xt': 1.4, 'rx 9070': 2.4, 'rx 9070 xt': 2.8,
  'arc a750': 0.9, 'arc a770': 1, 'arc b570': 1, 'arc b580': 1.2,
}
const laptopShare = 0.75

export function gpuSpeed(name: string | null | undefined): number | undefined {
  const text = (name ?? '').toLowerCase().replace(/\((r|tm)\)/g, ' ')
  const [, line, model, suffix, mobile] = /\b(rtx|rx|arc)\s*([ab]?\d{3,4})\s*(ti super|super|ti|xtx|xt|gre)?(m|s)?\b/.exec(text) ?? []
  const speed = line && speeds[[line, model, suffix].filter(Boolean).join(' ')]
  if (!speed) return
  return mobile || /laptop|mobile|max-q/.test(text) ? speed * laptopShare : speed
}

const gib = (hw: Hardware | undefined) => (hw?.vramBytes ?? 0) / 2 ** 30

/** Cards below the title's 8 GB minimum. 8 GB cards report a little under 8 GiB. */
export const smallCard = (hw: Hardware | undefined) => gib(hw) > 0 && gib(hw) < 7.5

/** The size on the box: a "6 GB" card reports 5.8 GiB. */
export function cardGigabytes(hw: Hardware | undefined): number | undefined {
  return gib(hw) >= 0.5 ? Math.round(gib(hw)) : undefined
}

// The game's own work for each object and person is what holds the frame rate
// on processors with few threads, whatever the card. In a run on a 6-core
// laptop Quality at full distance fell to 15 FPS. Max FPS is at the floor.
const reach: Record<string, [draw: string, density: string][]> = {
  'max-fps': [['40%', '25%'], ['40%', '25%'], ['40%', '25%']],
  performance: [['70%', '50%'], ['60%', '40%'], ['50%', '25%']],
  balanced: [['80%', '75%'], ['70%', '50%'], ['60%', '40%']],
  quality: [['100%', '100%'], ['80%', '75%'], ['70%', '50%']],
}

export function presetReach(id: string, hw: Hardware | undefined): [draw: string, density: string] {
  const threads = hw?.logicalCores || 16
  return reach[id][threads >= 16 ? 0 : threads >= 12 ? 1 : 2]
}

/**
 * Going over the budget is allowed. But full textures took Quality to 5.9 GB on
 * a 6 GB card with a budget of 5.0 GB, so there the sharper presets give up one level.
 */
export function presetTextures(id: string, hw: Hardware | undefined): string {
  if (smallCard(hw)) return id === 'quality' || id === 'balanced' ? '1 level down' : '2 levels down'
  return id === 'max-fps' && gib(hw) < 11.5 ? '1 level down' : 'full'
}

/** How far over the budget the estimate of a sharper mode may go. */
export const overBudget = 1.1

// A card has to be this much faster than the pixels of a mode ask for, and
// more so where Ray Reconstruction works on each of them.
const spare = 1.25
const spareTraced = 1.6
// Beer RR traces a ray for every pixel, and the engine runs the ray lists in
// one part, which holds this many. Past it the rest would be left out.
const mostRays = 65_535 * 32
const pixels = (output: string, scale: number) => {
  const [w, h] = output.split('x').map(Number)
  return w > 0 && h > 0 ? w * h * scale * scale : Infinity
}
const strong = (hw: Hardware | undefined, output: string, scale: number, factor = spare) =>
  (gpuSpeed(hw?.gpu) ?? 0) >= factor * pixels(output, scale) / 1e6

/** The modes Quality may pick for a picture of this size, sharpest first. */
const qualityScales = (output: string): [mode: string, scale: number][] => [
  ['native', 1], ['ultra quality', 0.77], ['quality', 2 / 3],
  // Half of 4K is still a whole 1080p. The game itself does no more on Series X.
  ...pixels(output, 1) > 2560 * 1440 ? [['balanced', 0.58], ['performance', 0.5]] as [string, number][] : [],
]
export const qualityModes = (output: string) => qualityScales(output).map(([mode]) => mode)

/**
 * The sharpest mode for Quality that the card has the speed and the memory for.
 * `fits` answers for the memory, with the settings the preset would write.
 */
export function qualityMode(hw: Hardware | undefined, output: string, fits: (mode: string) => boolean): string | undefined {
  return qualityScales(output).find(([mode, scale]) => strong(hw, output, scale) && fits(mode))?.[0]
}

/** The mode where none is within reach: the one that asks least of those Quality may pick. */
export const leastQuality = (output: string) => qualityModes(output).at(-1)!

/** Whether the console profile Series X is worth a thought: it holds about 1 GB more. */
export const roomForSeriesX = (hw: Hardware | undefined) => gib(hw) >= 11.5

/**
 * The mode in which Quality can have Beer RR, or none: an RTX 40 or 50 card with
 * 12 GB or more. The older ones run the Ray Reconstruction model slowly.
 */
export function beerMode(hw: Hardware | undefined, output: string, fits: (mode: string) => boolean): string | undefined {
  if (gib(hw) < 11.5 || (hw?.arch !== 'ada' && hw?.arch !== 'blackwell')) return
  return qualityScales(output).find(([mode, scale]) =>
    pixels(output, scale) <= mostRays && strong(hw, output, scale, spareTraced) && fits(mode))?.[0]
}
export const beerDetail: Values = { ray_reconstruction: 'on', raw_reflections: 'on' }

// Detail by the size of the card, each step on top of the ones before it.
const steps: [from: number, Values][] = [
  [9.5, { anisotropic_filtering: 'on' }],
  [11.5, { directional_shadow_quality: 'high' }],
  [15.5, { local_shadow_quality: 'high', reflection_quality: 'high' }],
  [23, { global_illumination_quality: 'high', water_quality: 'high', shadow_soft_shadows: 'high' }],
]

/** Detail settings (also in F10) that a preset sets for this card. The rest stay as they are. */
export function presetDetail(id: string, hw: Hardware | undefined, output: string): Values {
  if (id === 'max-fps') return {}
  // From the preset Low VRAM: memory for little to see.
  if (smallCard(hw)) {
    const detail: Values = { bvh_quality: 'low', hair_gpu_memory_budget: 'low' }
    return id === 'performance' ? { ...detail, texture_streaming_quality: 'low' } : detail
  }
  if (id === 'performance' || (gpuSpeed(hw?.gpu) ?? 0) < 1) return {}
  // Without speed to spare at this resolution only what costs next to nothing.
  const most = strong(hw, output, 2 / 3) ? Infinity : 1
  // Quality is one step ahead of Balanced.
  const reached = steps.filter(([from]) => gib(hw) >= from).length + Number(id === 'quality')
  const detail: Values = Object.assign({}, ...steps.slice(0, Math.min(reached, most)).map(([, values]) => values))
  if (id === 'quality' && gib(hw) >= 15.5 && most > 1) detail.full_reflections = 'on'
  return detail
}
