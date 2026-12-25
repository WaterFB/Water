import { state } from './state'

// What this PC's own runs reached, by the settings that decide it. The frame
// rate depends on the CPU, the GPU and the settings together, so it is measured
// and never guessed: settings that were not played yet have no figure.

export interface RunSpeed { fps: number; draws: number; samples: number }

const storeKey = 'water.run-speed'
/** Menus and loading screens draw far less than the open world. */
const worldDraws = 1500
/** The engine reports about every five seconds: one minute of play. */
const enough = 12
const kept = 24
const settingKeys = ['upscaler', 'upscaler_mode', 'ray_reconstruction', 'neural_rendering', 'frame_rate', 'frame_generation',
  'texture_detail', 'draw_scale', 'lod_scale', 'grass_lod', 'crowd_density', 'traffic_density', 'bvh_quality'] as const

let run: { key: string; ms: number[]; draws: number[] } | undefined

/** The title's own frames: frame generation is not counted in this line. */
export function worldSample(text: string): { ms: number; draws: number } | undefined {
  const found = text.match(/\b\d+(?:\.\d+)? fps, (\d+(?:\.\d+)?) ms\/frame \(.*\), (\d+) draws\/frame\b/)
  if (!found) return
  const [ms, draws] = [Number(found[1]), Number(found[2])]
  return ms > 0 && draws >= worldDraws ? { ms, draws } : undefined
}

export function speedKey(): string {
  const { launch } = state.config
  const hw = state.hardware
  return JSON.stringify([hw?.gpu ?? null, hw?.logicalCores ?? null, launch.console, launch.resolution, !!launch.lowVram,
    ...settingKeys.map(key => state.values[key] ?? 'default')])
}

function load(): [string, RunSpeed][] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(storeKey) ?? '[]')
    return Array.isArray(saved) ? saved.filter(item => Array.isArray(item) && typeof item[0] === 'string' && item[1]?.fps > 0) : []
  } catch {
    return []
  }
}

function middle(values: number[]): number {
  return [...values].sort((a, b) => a - b)[Math.floor(values.length / 2)]
}

export function startRunSpeed(): void {
  run = { key: speedKey(), ms: [], draws: [] }
}

export function noteRunSpeed(text: string): void {
  const sample = run && worldSample(text)
  if (!run || !sample) return
  run.ms.push(sample.ms)
  run.draws.push(sample.draws)
  if (run.ms.length < enough || run.ms.length % enough) return
  const { key } = run
  const speed: RunSpeed = { fps: 1000 / middle(run.ms), draws: middle(run.draws), samples: run.ms.length }
  try {
    localStorage.setItem(storeKey, JSON.stringify([[key, speed], ...load().filter(([other]) => other !== key)].slice(0, kept)))
  } catch { /* no figure is shown */ }
}

/** The last run with these settings on this PC, if one was long enough. */
export function measuredSpeed(): RunSpeed | undefined {
  const key = speedKey()
  return load().find(([other]) => other === key)?.[1]
}
