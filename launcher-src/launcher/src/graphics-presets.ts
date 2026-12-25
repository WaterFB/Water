import { evaluateConfigFit } from './budget'
import { allowsNative, outputSize } from './controls'
import { t } from './i18n'
import { flushSettingWrites, forkDefaultProfile, saveConfig } from './persistence'
import { beerDetail, beerMode, cardGigabytes, leastQuality, overBudget, presetDetail, presetReach, presetTextures, qualityMode, qualityModes, roomForSeriesX, smallCard } from './preset-fit'
import { dlssFgStackState, isNvidiaGpu, settingValue } from './render'
import { state } from './state'
import type { LaunchOptions, Values } from './types'
import { views } from './views'

export type GraphicsPreset = {
  launch: Partial<LaunchOptions>
  settings: Values
  /** Detail for this card. It is written with the preset, but changing it later keeps the preset. */
  detail?: Values
}

export function lowVramCard(): boolean {
  return smallCard(state.hardware)
}

// Water 0.1.0's tested setup for a 6 GB card (Trial 27), which was once the
// default for everyone. It is optional now, and leaving it undoes all of it.
// It has no texture bias of its own: -0.5 made the engine ease the title's
// upscaler bias, which left textures softer than the output size calls for.
const lowVramLaunch: Partial<LaunchOptions> = {
  console: 'series-s',
  resolution: '1664x936',
  streamBudget: 384,
  cardBudget: 5300,
  keptMipsMb: 1,
  mipBias: null,
  subrenderWorkers: 0,
  lowVram: true,
}
const lowVramDetail: Values = {
  // Free of memory, but 0.5 brought out the grain of traced shadows and asphalt.
  upscaler_sharpening: '0.3',
  depth_of_field: 'off',
  motion_blur: 'off',
  local_shadow_quality: 'low',
  directional_shadow_quality: 'low',
  texture_quality: 'medium',
  global_illumination_quality: 'medium',
  lighting_quality: 'high',
  particle_quality: 'medium',
  reflection_quality: 'low',
  subsurface_scatter_quality: 'high',
  decal_quality: 'high',
  fur_display_quality: 'high',
  pom_quality: 'ultra',
  // Low traces so few of the pixels that sun shadows look grainy. The frame rate
  // of these cards' PCs is held by the CPU, and this is the GPU's work.
  rt_directional_shadows: 'medium',
  rt_local_shadows: 'low',
  vrs_enabled: 'off',
  timecycle_quality: 'high',
  lens_flares_screen_res_div_exponent: '2',
  tex_lod_scale_global: '0.5',
  grass_lod: '0.25',
  texture_streaming_quality: 'low',
  ped_max_texture_quality: 'low',
  ped_prop_max_texture_quality: 'low',
  vehicle_max_texture_quality: 'medium',
  weapon_max_texture_quality: 'low',
  hair_gpu_memory_budget: 'low',
  bvh_quality: 'low',
  decoration_resolution_shift: '1',
  small_cull_threshold: '4',
  vehicle_hd_count: '0',
}
const lowVramPicture: Values = {
  upscaler_mode: 'performance',
  texture_detail: '2 levels down',
  draw_scale: '40%',
  lod_scale: '0.25',
  crowd_density: '10%',
  traffic_density: '10%',
}

/** What another preset has to put back when it replaces the low VRAM one. */
function leaveLowVram(): GraphicsPreset {
  const { launch } = state.config
  if (!launch.lowVram) return { launch: {}, settings: {} }
  const defaults = state.boot.defaultLaunch
  const keys = (Object.keys(lowVramLaunch) as (keyof LaunchOptions)[]).filter(key => launch[key] === lowVramLaunch[key])
  return {
    launch: { ...Object.fromEntries(keys.map(key => [key, defaults[key]])), lowVram: false },
    settings: Object.fromEntries(Object.entries(lowVramDetail)
      .filter(([key, value]) => settingValue(key) === value).map(([key]) => [key, 'default'])),
  }
}

const profiles: { id: string; label: string; mode: string; lod?: string; hint: string; plain?: string }[] = [
  // The CPU holds the frame rate here, by the number of draws: nearer detail,
  // more small objects left out and thinner crowds are what buys frames.
  { id: 'max-fps', label: 'Max FPS', mode: 'performance', lod: '0.25', hint: 'Highest FPS for {0} GB GPUs. Softer image.',
    plain: 'Highest FPS. Softer image.' },
  { id: 'performance', label: 'Performance', mode: 'balanced', hint: 'Smooth FPS with clean visuals.' },
  { id: 'balanced', label: 'Balanced', mode: 'quality', hint: 'Best mix of sharpness and FPS for your {0} GB card.',
    plain: 'Best mix of sharpness and FPS.' },
  { id: 'quality', label: 'Quality', mode: 'quality', hint: 'The best picture for your hardware.' },
]

/** A preset's one line, with the size of this card where it names one. */
export function presetHint({ hint, plain }: { hint: string; plain?: string }): string {
  if (!plain) return t(hint)
  const size = cardGigabytes(state.hardware)
  return size ? t(hint, size) : t(plain)
}

// Adapted from recompdev/tequila v0.3.0 (49973e7, GPL-3.0) and LMB v0.6.3.
// Only the console selector owns these detail overrides.
const proDetail: Values = {
  bvh_quality: 'ultra',
  rt_directional_shadows: 'low',
  rt_lod_light_shadows: 'on',
  rt_dynamic_shadows: 'on',
  global_illumination_quality: 'high',
  reflection_quality: 'high',
  mirror_quality: 'high',
  directional_shadow_quality: 'high',
  local_shadow_quality: 'high',
  shadow_soft_shadows: 'high',
  directional_screen_space_shadow_quality: '2',
  lighting_quality: 'high',
  particle_quality: 'high',
  subsurface_scatter_quality: 'high',
  tessellation: 'high',
  texture_quality: 'high',
  volumetrics_quality: 'medium',
  water_quality: 'high',
  async_compute_enabled: 'on',
  damage_models_enabled: 'on',
  decal_quality: 'high',
  decoration_resolution_shift: '0',
  deepsurface_quality: 'high',
  fur_display_quality: 'high',
  hair_gpu_memory_budget: 'high',
  hair_simulation_quality: 'high',
  texture_streaming_quality: 'medium',
  ped_max_texture_quality: 'high',
  ped_prop_max_texture_quality: 'high',
  pom_quality: 'high',
  shadow_alpha_shadow_quality: 'high',
  shadow_alpha_tinted_shadows: 'on',
  shadow_grass_shadows: 'high',
  shadow_long_shadows: 'on',
  shadow_particle_shadows: 'on',
  tree_tessellation_enabled: 'off',
  vehicle_max_texture_quality: 'ultra',
  vehicle_hd_count: '2',
  volumetrics_lighting_quality: 'medium',
  volumetrics_raymarch_resolution_unclamped: 'on',
  water_lighting_quality: 'high',
  water_simulation_quality: 'high',
  water_surface_wave_sim_quality: 'high',
  weapon_max_texture_quality: 'medium',
  map_msaa: 'on',
  vrs_enabled: 'on',
  timecycle_quality: 'medium',
}

export function activeConsoleProfile() {
  if (state.config.launch.console !== 'series-x') return 'series-s'
  // Pro is stored as Series X plus overrides, with no separate profile ID.
  // A majority distinguishes a customized Pro from isolated Series X tweaks.
  const entries = Object.entries(proDetail)
  const matches = entries.filter(([key, value]) => settingValue(key) === value)
  return matches.length > entries.length / 2 ? 'ps5-pro' : 'series-x'
}

/** A preset's picture under another console profile, without frame generation, which stays the player's. */
function pictureFor(id: string, console: string): GraphicsPreset & { beer: boolean } {
  const preset = graphicsPresets(console).find(item => item.id === id)!
  const { frame_generation: _, frame_generator: __, ...settings } = presetEdit(preset).settings
  const { useMfgUnlocker: ___, ...launch } = preset.launch
  return { launch, settings, beer: preset.beer }
}

export function consoleProfileEdit(id: string): GraphicsPreset {
  const pro = id === 'ps5-pro'
  if (!pro && activeConsoleProfile() !== 'ps5-pro') {
    // Low VRAM is a Series S setup with a small picture and tight limits. Series X takes its place whole.
    if (id !== 'series-s' && state.config.launch.lowVram) {
      const { launch, settings } = pictureFor('balanced', id)
      return { launch: { ...launch, console: id }, settings }
    }
    return { launch: { console: id }, settings: smallerPicture(id) }
  }
  if (pro) {
    const owned = proSettings()
    // The console's detail would be lost behind a small upscaler mode and coarse
    // textures, so the picture of Quality comes with it. Another preset can be
    // picked on top, and leaves the detail alone.
    const { launch, settings, beer } = pictureFor('quality', id)
    if (beer) Object.assign(owned, beerDetail)
    return { launch: { ...launch, console: 'series-x' }, settings: { ...settings, ...owned } }
  }
  const left = leavePro()
  return { launch: { console: id }, settings: { ...left, ...smallerPicture(id), ...ownDetail(id, left) } }
}

function proSettings(): Values {
  const nvidia = isNvidiaGpu()
  return { ...proDetail, ray_reconstruction: nvidia ? 'on' : 'default', reflex: nvidia ? 'boost' : 'default' }
}

/** The detail the preset in use has for this card. PS5 Pro stood in its place, and what the player set stays. */
function ownDetail(console: string, left: Values): Values {
  const current = graphicsPresets().find(matchesPreset)?.id
  const detail = graphicsPresets(console).find(item => item.id === current)?.detail ?? {}
  const free = (key: string) => (left[key] ?? settingValue(key)) === 'default'
  // Beer RR is nothing without Ray Reconstruction.
  const beer = Object.keys(beerDetail).every(free)
  return Object.fromEntries(Object.entries(detail).filter(([key]) => free(key) && (beer || !(key in beerDetail))))
}

/** Takes back what PS5 Pro set, but for what the player changed since. */
function leavePro(): Values {
  const dlss = isNvidiaGpu() && ['default', 'dlss'].includes(settingValue('upscaler'))
  return Object.fromEntries(Object.entries({ ...proSettings(), raw_reflections: 'on' })
    .filter(([key, value]) => settingValue(key) === value)
    .map(([key]) => [key, key === 'reflex' && dlss ? 'on' : 'default']))
}

/** Series S stops at 1440p, where the modes Quality has for 4K alone are too soft. */
function smallerPicture(console: string): Values {
  const { resolution, ultrawide } = state.config.launch
  const quality = graphicsPresets().find(matchesPreset)?.id === 'quality' && !presetOverrides().includes('upscaler_mode')
  const modes = qualityModes(outputSize(console, resolution, state.hardware, ultrawide))
  return quality && !modes.includes(settingValue('upscaler_mode')) ? { upscaler_mode: modes.at(-1)! } : {}
}

export function presetOverrides() {
  const pins = state.config.linux?.pins
  return (['upscaler', 'upscaler_mode', 'frame_generation'] as const).filter(key => pins?.[key])
}

export function smartFrameGeneration(enabled = true): GraphicsPreset {
  // Keep the unlocker choice: RTX 20/30 load it at launch to switch DLSS on in F10.
  if (!enabled) return { launch: {}, settings: { frame_generation: 'default' } }
  const multiplier = state.config.linux?.pins.frame_generation ?? '2x'
  const { provider, streamlineReady, mfgReady } = dlssFgStackState(multiplier, 'dlss')
  // Never trade away the player's neural rendering preference in an automatic preset.
  const unlock = provider === 'unlocker' && streamlineReady && mfgReady && settingValue('neural_rendering') !== 'on'
  const dlss = streamlineReady && (provider === 'native' || provider === 'int8' || unlock)
  return {
    launch: { useMfgUnlocker: unlock },
    settings: { frame_generator: dlss ? 'dlss' : 'fsr', frame_generation: '2x' },
  }
}

/** Every preset for this PC, under the console profile in use or `profile`. */
export function graphicsPresets(profile = activeConsoleProfile()) {
  const nvidia = isNvidiaGpu()
  const fg = smartFrameGeneration()
  const pins = presetOverrides()
  const leave = leaveLowVram()
  const hw = state.hardware
  // The console profile PS5 Pro owns the detail settings while it is on.
  const pro = profile === 'ps5-pro'
  const under = pro ? 'series-x' : profile
  const presets = profiles.map(profile => {
    const [draw, density] = presetReach(profile.id, hw)
    const launch: Partial<LaunchOptions> = { ...leave.launch, ...fg.launch }
    if (launch.console) launch.console = under
    const settings: Values = {
      ...leave.settings,
      ...fg.settings,
      upscaler: nvidia ? 'dlss' : 'fsr', upscaler_mode: profile.mode,
      texture_detail: presetTextures(profile.id, hw),
      draw_scale: draw, lod_scale: profile.lod ?? 'default',
      crowd_density: density, traffic_density: density,
    }
    const seen = (console: string) => {
      const target = { ...state.config.launch, ...launch, console }
      return { target, output: outputSize(console, target.resolution, hw, target.ultrawide) }
    }
    const best = (console: string) => {
      const { target, output } = seen(console)
      const fits = (extra: Values) => (mode: string) => {
        if (mode === 'native' && !allowsNative(console, target.resolution, settings.upscaler, nvidia, hw, target.ultrawide)) return false
        const fit = evaluateConfigFit(hw, { ...state.config, launch: target }, { ...settings, ...extra, upscaler_mode: mode })
        return fit.budget_gb > 0 && fit.estimated_gb <= fit.budget_gb * overBudget
      }
      const beer = !nvidia || pins.length ? undefined : beerMode(hw, output, fits(beerDetail))
      return { beer, mode: beer ?? qualityMode(hw, output, fits({})) }
    }
    // Series X where the card has the memory and the speed for it. One that was
    // picked by hand stays on any card.
    const seriesX = profile.id === 'quality' && !pro && roomForSeriesX(hw) && best('series-x').mode !== undefined
    const console = seriesX ? 'series-x' : under
    if (console !== state.config.launch.console) launch.console = console
    const { output } = seen(console)
    const detail = pro ? {} : presetDetail(profile.id, hw, output)
    let beer = false
    if (profile.id === 'quality') {
      const found = best(console)
      const { mode } = found
      beer = !!found.beer
      if (beer && !pro) Object.assign(detail, beerDetail)
      settings.upscaler_mode = mode ?? leastQuality(output)
    }
    for (const key of pins) delete settings[key]
    return { ...profile, launch, settings, detail, seriesX, beer }
  })
  const settings: Values = { ...lowVramDetail, ...fg.settings, upscaler: nvidia ? 'dlss' : 'fsr', ...lowVramPicture }
  for (const key of pins) delete settings[key]
  return [{
    id: 'low-vram', label: 'Low VRAM (6 GB)',
    hint: 'Tuned for 6 GB cards. Tight memory limits, short draw distance and Performance upscaling.',
    launch: { ...lowVramLaunch, ...fg.launch }, settings, detail: {} as Values, seriesX: false, beer: false,
  }, ...presets]
}

/** The edit that picks a preset: its settings, its detail for this card, and the last preset's detail taken back. */
function presetEdit(preset: ReturnType<typeof graphicsPresets>[number]): GraphicsPreset {
  const presets = graphicsPresets()
  const last = presets.find(matchesPreset) ?? presets.find(item => item.id === presetHistory()?.id)
  const back = Object.entries(last?.detail ?? {}).filter(([key, value]) => settingValue(key) === value).map(([key]) => [key, 'default'])
  // Series X that came with Quality goes with it.
  const launch = { ...preset.launch }
  if (last?.seriesX && !preset.seriesX && !launch.console && activeConsoleProfile() === 'series-x') launch.console = 'series-s'
  // Low VRAM is a Series S setup: it takes the place of PS5 Pro, which the other presets leave alone.
  const pro = preset.id === 'low-vram' && activeConsoleProfile() === 'ps5-pro' ? leavePro() : {}
  // The detail comes last: leaving Low VRAM puts some of the same settings back.
  return { launch, settings: { ...pro, ...Object.fromEntries(back), ...preset.settings, ...preset.detail } }
}

/** The preset a new setup starts on. Saved profiles never go through this. */
export function startingPreset(): { id: string } | undefined {
  const bytes = state.hardware?.vramBytes ?? 0
  if (bytes <= 0) return
  if (lowVramCard()) return { id: 'max-fps' }
  return { id: bytes < 11.5 * 2 ** 30 ? 'balanced' : 'quality' }
}

/**
 * Picks the preset for this card once, on the first run. Any saved launcher
 * option or game setting means a profile already exists, and it stays as it is.
 */
export function applyStartingPreset(): void {
  if (!state.boot?.firstRun || state.startingPresetDone || state.hardwarePending || !state.settingsLoaded) return
  state.startingPresetDone = true
  const start = startingPreset()
  const preset = start && graphicsPresets().find(item => item.id === start.id)
  if (!start || !preset || state.config.activeProfile !== 'Default' || Object.keys(state.values).length) return
  // Frame generation costs video memory, so it stays the player's own choice.
  // Beer RR is heavy and new: picking Quality turns it on, a first start does not.
  const { frame_generation: _, frame_generator: __, ray_reconstruction: ___, raw_reflections: ____, ...settings } = presetEdit(preset).settings
  applyWithUndo({ launch: { console: preset.launch.console ?? state.config.launch.console }, settings }, t(preset.label), start.id)
  historyEntry = undefined
}

// Frame generation is independently adjustable and runtime availability can change.
// Quality keeps its name in each of its modes, also when the resolution changes.
export function matchesPreset({ id, launch, settings }: GraphicsPreset & { id?: string }): boolean {
  return !state.hardwarePending &&
    !!launch.lowVram === !!state.config.launch.lowVram &&
    (!launch.lowVram || Object.entries(lowVramLaunch).every(([key, value]) => state.config.launch[key as keyof LaunchOptions] === value)) &&
    Object.entries(settings).every(([key, value]) =>
      key === 'frame_generation' || key === 'frame_generator' || settingValue(key) === value
      || id === 'quality' && key === 'upscaler_mode' && qualityModes(outputSize(state.config.launch.console, state.config.launch.resolution, state.hardware, state.config.launch.ultrawide))
        .includes(settingValue(key)))
}

export function needsMoreVram(id: string): boolean {
  const bytes = state.hardware?.vramBytes
  return id === 'ps5-pro' && bytes != null && bytes > 0 && bytes < 11.5 * 2 ** 30
}

export function applyPreset({ launch, settings }: GraphicsPreset, label?: string): void {
  if (Object.keys(launch).length) {
    Object.assign(state.config.launch, launch)
    void saveConfig(Object.keys(settings).length ? undefined : label).catch(() => undefined) // saveConfig reports the error.
  }
  void applyPresetSettings(settings, label)
}

export function applyPresetSettings(settings: Values, label?: string): Promise<void> {
  if (!Object.keys(settings).length) return Promise.resolve()
  for (const [key, value] of Object.entries(settings)) {
    state.pendingSettingWrites[key] = value
    if (value === 'default') delete state.values[key]
    else state.values[key] = value
  }
  return flushSettingWrites(label)
}

// `console`: the action was a pick of the console profile, whose row then has the Undo.
let historyEntry: { profile: string; dataDir: string; id?: string; undo?: GraphicsPreset; console?: boolean } | undefined

export function clearPresetHistory(): void {
  historyEntry = undefined
}

export function presetHistory(currentId?: string) {
  if (currentId && state.settingsLoaded) {
    const { activeProfile: profile, paths: { dataDir } } = state.config
    if (historyEntry?.profile !== profile || historyEntry?.dataDir !== dataDir) {
      historyEntry = { profile, dataDir, id: currentId }
    } else historyEntry.id = currentId
  }
  if (historyEntry?.profile === state.config.activeProfile && historyEntry?.dataDir === state.config.paths.dataDir) {
    return historyEntry
  }
}

// Capture only keys owned by that action, including missing INI overrides.
export function presetUndo(edit: GraphicsPreset): GraphicsPreset {
  const launch = state.config.launch
  return {
    launch: Object.fromEntries(Object.keys(edit.launch).map(key => [key, launch[key as keyof LaunchOptions]])),
    settings: Object.fromEntries(Object.keys(edit.settings).map(key => [key, settingValue(key, 'saved')])),
  }
}

export function applyWithUndo(edit: GraphicsPreset, label: string, tier?: string): void {
  if (state.hardwarePending || !state.settingsLoaded || state.editingProfile) return
  const undo = presetUndo(edit)
  const id = tier ?? presetHistory()?.id ?? graphicsPresets().find(matchesPreset)?.id
  if (state.config.activeProfile === 'Default') forkDefaultProfile()
  historyEntry = { profile: state.config.activeProfile, dataDir: state.config.paths.dataDir, id, undo, console: !tier && !!edit.launch.console }
  applyPreset(edit, label)
  views.refreshSettingsViewPreservingFocus()
}

export function applyConsoleProfile(id: string): void {
  if (!['series-s', 'series-x', 'ps5-pro'].includes(id)) return
  applyWithUndo(consoleProfileEdit(id), t('Console profile'))
}

export function applyGraphicsPreset(id: string): void {
  const preset = graphicsPresets().find(item => item.id === id)
  if (preset) applyWithUndo(presetEdit(preset), t(preset.label), id)
}

export function undoGraphicsPreset(): void {
  const entry = presetHistory()
  if (!entry?.undo || state.editingProfile) return
  for (const key of presetOverrides()) delete entry.undo.settings[key]
  applyPreset(entry.undo, t('Undo'))
  entry.undo = undefined
  views.refreshSettingsViewPreservingFocus()
}

export function experimentalOverrides(): string[] {
  // A Pro profile can have extra overrides. Keep its curated detail intact.
  const pro = activeConsoleProfile() === 'ps5-pro'
  const curated = pro ? proDetail : graphicsPresets().find(matchesPreset)?.detail ?? {}
  return [...state.definitions.values()]
    .filter(({ advanced, key }) => advanced && settingValue(key) !== 'default' && settingValue(key) !== curated[key])
    .map(def => def.key)
}

export function resetExperimental(): void {
  const settings = Object.fromEntries(experimentalOverrides().map(key => [key, 'default']))
  applyPreset({ launch: {}, settings }, t('Reset'))
  views.refreshSettingsViewPreservingFocus()
}
