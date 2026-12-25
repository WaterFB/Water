import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { registerHooks } from 'node:module'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { launcherScript, modules, statements } from './launcher-source.mjs'
import { allowsNative, defaultUpscalerMode, launchFields, outputSize, segmentedTitleControls } from '../src/controls.ts'
import * as presetFit from '../src/preset-fit.ts'

registerHooks({
  resolve: (specifier, context, next) => next(specifier === './controls' ? specifier + '.ts' : specifier, context),
})
const { evaluateConfigFit } = await import('../src/budget.ts')

const source = modules.find(m => m.fileName === 'graphics-presets.ts')
const names = ['runtimeInstallStatus', 'runtimePercent', 'drawRuntimeProgress', 'frameGenProvider', 'warnNeuralRendering', 'launchHook', 'selectedLaunchHook', 'unlockerRelevant', 'selectedFrameGenProvider', 'neuralRenderingWarning', 'settingValue', 'dlssFgStackState', 'renderPresetRow', 'graphicsSummary',
  'applySetupFix', 'recommendedPreset', 'frameGenerationOptions', 'frameGeneratorNotes', 'selectedRuntimes', 'runtimePlan', 'vendor', 'isTitleModified',
  'renderConsoleProfileControl', 'renderChoices', 'renderSegmentedHtml', 'renderLaunchFieldRow', 'fields',
  'displayChoice', 'renderPlayProfiles', 'renderDlssRuntimeCallouts', 'defaultResolutionLabel', 'formatChoiceLabel']
const nodes = [
  ...source.statements.filter(node => !ts.isImportDeclaration(node)),
  ...statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text) ||
    ts.isVariableStatement(node) && node.declarationList.declarations[0].name.getText() === 'TITLE_CASE'),
]
const script = launcherScript(nodes.map(node => node.getText().replace(/^export /, '')).join('\n'))
const title = readFileSync(new URL('../../crates/larp-game/src/settings.rs', import.meta.url), 'utf8')
const advanced = [...title.matchAll(/untested\("([^"]+)".*/g)]
const t = (text, ...args) => text.replace(/\{(\d+)\}/g, (_, i) => args[i])

function fixture(arch = 'ampere') {
  const app = {
    config: { activeProfile: 'Default', profiles: {}, launch: { console: 'series-s', resolution: 'default',
      useMfgUnlocker: false, dlssInt8: 'off' }, paths: { dataDir: 'data', larpExe: 'test' } },
    settingsLoaded: true, hardwarePending: false, hardware: { arch, vramBytes: 12 * 2 ** 30, displayWidth: 1920, displayHeight: 1080 },
    definitions: new Map(advanced.map(([, key]) => [key, { key, advanced: true }])),
    values: { frame_rate: '40', motion_blur: 'on', depth_of_field: 'off', hdr: 'on', gamma: '10', panel_scale: '75%' },
    hdrSliderFields: [], writes: [], pendingSettingWrites: {}, packages: [], runtimesChecked: true,
    t, tx: t, listSeparator: () => ', ', esc: String, icons: {}, launchFields, consoleField: launchFields.find(f => f.key === 'console'),
    isLaunchModified: () => false, defaultUpscalerMode, ...presetFit, allowsNative, evaluateConfigFit, outputSize, segmentedTitleControls,
    isNvidiaGpu: () => arch !== 'rdna3', isBusyProcess: () => false, getFieldDimState: () => ({ disabled: false }),
    renderFitHint: () => '', renderResolutionSelectHtml: () => app.defaultResolutionLabel(),
    renderProfileSelect: () => '<select>',
    forkDefaultProfile() { app.config.activeProfile = 'Mine' },
    refreshSettingsViewPreservingFocus() {}, saveConfig: async () => {},
    flushSettingWrites() { app.writes.push(app.pendingSettingWrites); app.pendingSettingWrites = {} },
  }
  runInNewContext(script, app)
  return app
}

// What PS5 Pro writes besides the console's own detail: the picture of Quality.
const pictureKeys = ['upscaler', 'upscaler_mode', 'texture_detail', 'draw_scale', 'lod_scale', 'crowd_density', 'traffic_density']
const consoleDetail = batch => Object.fromEntries(Object.entries(batch).filter(([key]) => !pictureKeys.includes(key)))

test('the four graphics tiers above Low VRAM preserve the console profile and personal choices on both vendors', () => {
  for (const arch of ['blackwell', 'rdna3']) {
    const app = fixture(arch)
    app.packages = [{ id: 'streamline', status: 'Verified' }]
    const personal = { ...app.values }
    const nvidia = arch === 'blackwell'
    app.applyConsoleProfile('ps5-pro')
    assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    assert.equal(app.config.launch.console, 'series-x')
    assert.match(app.graphicsSummary(), /^PS5 Pro/)
    const pro = consoleDetail(app.writes[0])
    assert.equal(app.writes[0].upscaler_mode, 'quality')
    assert.equal(pro.tree_tessellation_enabled, 'off')
    assert.equal(pro.bvh_quality, 'ultra')
    assert.equal(pro.ray_reconstruction, nvidia ? 'on' : 'default')
    assert.equal(pro.reflex, nvidia ? 'boost' : 'default')
    assert.equal(app.experimentalOverrides().length, 0)
    for (const [key, value] of Object.entries(pro)) {
      const line = advanced.find(([, name]) => key === name)?.[0]
      if (!line) {
        assert.ok(title.includes('key: "' + key + '"'), key)
        continue
      }
      if (value === 'default') continue
      const table = line.match(/, (QUALITY|SWITCH), When::/)?.[1]
      const choices = table ? title.split('const ' + table + ':')[1].split('];')[0] : line
      assert.ok(choices.includes('c("' + value + '",'), key + '=' + value)
    }
    for (const key of ['desired_fps', 'graphics_quality_preset', 'first_person', 'resolution', ...Object.keys(personal)]) {
      assert.ok(!(key in pro), key)
    }
    assert.deepEqual(Array.from(app.graphicsPresets(), preset => preset.id), ['low-vram', 'max-fps', 'performance', 'balanced', 'quality'])
    for (const [id, mode, draw, density] of [
      ['max-fps', 'performance', '40%', '25%'], ['performance', 'balanced', '70%', '50%'],
      ['balanced', 'quality', '80%', '75%'], ['quality', 'quality', '100%', '100%'],
    ]) {
      app.values.lod_scale = '0.5'
      app.applyGraphicsPreset(id)
      const batch = app.writes.at(-1)
      assert.deepEqual(Object.keys(batch).sort(), Object.keys(app.writes[1]).sort())
      for (const key of Object.keys(pro)) {
        assert.ok(!(key in batch), key)
        assert.equal(app.settingValue(key), pro[key])
      }
      assert.equal(batch.draw_scale, draw)
      assert.equal(batch.lod_scale, id === 'max-fps' ? '0.25' : 'default')
      assert.equal(batch.crowd_density, density)
      assert.equal(batch.traffic_density, density)
      assert.equal(batch.texture_detail, 'full')
      assert.equal(batch.upscaler_mode, mode)
      assert.equal(batch.upscaler, nvidia ? 'dlss' : 'fsr')
      assert.equal(batch.frame_generator, batch.upscaler)
      assert.equal(batch.frame_generation, '2x')
      assert.equal(app.activeConsoleProfile(), 'ps5-pro')
      assert.equal(app.config.launch.resolution, 'default')
      for (const [key, value] of Object.entries(personal)) assert.equal(app.values[key], value)
      assert.equal(app.graphicsPresets().find(app.matchesPreset).id, id)
    }
    assert.equal(app.writes.length, 5)
    for (const id of ['series-x', 'series-s']) {
      assert.equal(app.activeConsoleProfile(), 'ps5-pro')
      app.applyConsoleProfile(id)
      const reset = app.writes.at(-1)
      assert.deepEqual(Object.keys(reset).sort(), Object.keys(pro).sort())
      for (const [key, value] of Object.entries(reset)) {
        assert.equal(value, key === 'reflex' && nvidia ? 'on' : 'default', key)
      }
      assert.equal(app.activeConsoleProfile(), id)
      assert.equal(app.graphicsPresets().find(app.matchesPreset).id, 'quality')
      app.undoGraphicsPreset()
      assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    }
  }
})

// The card and the processor, and what Quality makes of them at the screen's size.
function pc(gpu, arch, gb, width, height, logicalCores = 16) {
  const app = fixture(arch)
  const vendorId = arch.startsWith('rdna') ? 0x1002 : 0x10de
  Object.assign(app.hardware, { gpu, vendorId, vramBytes: gb * 2 ** 30, displayWidth: width, displayHeight: height, logicalCores })
  app.boot = { defaultLaunch: { mipBias: null, cardBudget: null, streamBudget: null, keptMipsMb: null, resolution: 'default', console: 'series-s' } }
  app.pick = id => { app.applyGraphicsPreset(id); return app.writes.at(-1) }
  app.preset = () => app.graphicsPresets().find(app.matchesPreset)?.id
  return app
}

test('Quality goes from Quality to Ultra Quality and native with the card and the screen', () => {
  for (const [gpu, arch, gb, w, h, mode] of [
    ['NVIDIA GeForce RTX 4050 Laptop GPU', 'ada', 5.78, 1920, 1080, 'quality'],
    ['NVIDIA GeForce RTX 3060', 'ampere', 12, 1920, 1080, 'quality'],
    ['NVIDIA GeForce RTX 4060', 'ada', 8, 1920, 1080, 'quality'],
    ['NVIDIA GeForce RTX 3070 Ti', 'ampere', 8, 1920, 1080, 'ultra quality'],
    ['NVIDIA GeForce RTX 3080 Ti', 'ampere', 12, 1920, 1080, 'ultra quality'],
    // With Beer RR, which takes some of the speed.
    ['NVIDIA GeForce RTX 4070', 'ada', 12, 1920, 1080, 'quality'],
    ['NVIDIA GeForce RTX 4080', 'ada', 16, 1920, 1080, 'ultra quality'],
    ['NVIDIA GeForce RTX 4090', 'ada', 24, 1920, 1080, 'native'],
    ['NVIDIA GeForce RTX 4070', 'ada', 12, 2560, 1440, 'quality'],
    ['NVIDIA GeForce RTX 4080 SUPER', 'ada', 16, 2560, 1440, 'quality'],
    ['NVIDIA GeForce RTX 5090', 'blackwell', 32, 2560, 1440, 'quality'],
    // FSR has its native mode on the Series X profile alone.
    ['AMD Radeon RX 7900 XTX', 'rdna3', 24, 1920, 1080, 'native'],
    ['AMD Radeon RX 9060 XT', 'rdna4', 8, 1920, 1080, 'quality'],
    ['Some new card', 'unknown', 24, 1920, 1080, 'quality'],
  ]) {
    const app = pc(gpu, arch, gb, w, h)
    assert.equal(app.pick('quality').upscaler_mode, mode, gpu + ' ' + h)
    assert.equal(app.preset(), 'quality')
    assert.equal(app.pick('balanced').upscaler_mode, 'quality')
  }
})

test('Quality stays Quality when its mode is changed, and is no other preset', () => {
  const app = pc('NVIDIA GeForce RTX 4090', 'ada', 24, 1920, 1080)
  app.pick('quality')
  app.values.upscaler_mode = 'quality'
  assert.equal(app.preset(), 'quality')
  app.values.upscaler_mode = 'performance'
  assert.equal(app.preset(), undefined)
})

test('a 6 GB laptop gets shorter distances, coarser textures and less hidden memory, and keeps its Max FPS', () => {
  const app = pc('NVIDIA GeForce RTX 4050 Laptop GPU', 'ada', 5.78, 1920, 1080, 12)
  const quality = app.pick('quality')
  assert.deepEqual([quality.draw_scale, quality.crowd_density, quality.traffic_density, quality.texture_detail], ['80%', '75%', '75%', '1 level down'])
  assert.deepEqual([quality.bvh_quality, quality.hair_gpu_memory_budget], ['low', 'low'])
  assert.ok(!('anisotropic_filtering' in quality))
  const fast = app.pick('max-fps')
  assert.deepEqual([fast.draw_scale, fast.lod_scale, fast.crowd_density, fast.texture_detail], ['40%', '0.25', '25%', '2 levels down'])
  // The detail that came with Quality goes with it.
  assert.deepEqual([fast.bvh_quality, fast.hair_gpu_memory_budget], ['default', 'default'])
  app.pick('low-vram')
  assert.equal(app.settingValue('bvh_quality'), 'low')
  assert.equal(app.preset(), 'low-vram')
  // Leaving Low VRAM puts its settings back, but not those Quality wants.
  app.pick('quality')
  assert.equal(app.settingValue('bvh_quality'), 'low')
  assert.equal(app.settingValue('texture_streaming_quality'), 'default')
  assert.equal(app.preset(), 'quality')
})

test('every preset is told apart on every kind of processor', () => {
  for (const threads of [8, 12, 16, 0]) {
    const app = pc('NVIDIA GeForce RTX 4050 Laptop GPU', 'ada', 5.78, 1920, 1080, threads)
    for (const id of ['max-fps', 'performance', 'balanced', 'quality', 'low-vram']) {
      app.pick(id)
      assert.equal(app.preset(), id, threads + ' ' + id)
    }
  }
})

test('strong cards get more detail with Quality, which a preset without it takes back', () => {
  const app = pc('NVIDIA GeForce RTX 4080', 'ada', 16, 2560, 1440)
  const batch = app.pick('quality')
  assert.equal(batch.anisotropic_filtering, 'on')
  assert.equal(batch.full_reflections, 'on')
  assert.equal(batch.reflection_quality, 'high')
  assert.equal(app.activeConsoleProfile(), 'series-x')
  for (const [key, value] of Object.entries(app.graphicsPresets().at(-1).detail)) {
    assert.ok(title.includes('key: "' + key + '"') || title.includes('untested("' + key + '"'), key)
    assert.ok(['on', 'high', 'low'].includes(value), key)
  }
  // Curated, so not counted as experimental. A change by hand is, and it stays.
  assert.equal(app.experimentalOverrides().length, 0)
  app.values.reflection_quality = 'ultra'
  assert.deepEqual(Array.from(app.experimentalOverrides()), ['reflection_quality'])
  assert.equal(app.preset(), 'quality')
  const next = app.pick('performance')
  assert.equal(next.full_reflections, 'default')
  assert.ok(!('reflection_quality' in next))
  assert.equal(app.values.reflection_quality, 'ultra')
  app.undoGraphicsPreset()
  assert.equal(app.values.full_reflections, 'on')
  // At 4K the same card has no speed left for it.
  const large = pc('NVIDIA GeForce RTX 4080', 'ada', 16, 3840, 2160)
  large.config.launch.console = 'series-x'
  assert.ok(!('full_reflections' in large.pick('quality')))
})

test('Beer RR comes with Quality on strong RTX 40 and 50 cards alone, and goes with it', () => {
  const beer = (gpu, arch, gb, w, h, console = 'series-s') => {
    const app = pc(gpu, arch, gb, w, h)
    app.config.launch.console = console
    const batch = app.pick('quality')
    assert.equal(batch.raw_reflections, batch.ray_reconstruction, gpu)
    return batch.raw_reflections === 'on'
  }
  assert.ok(beer('NVIDIA GeForce RTX 4080', 'ada', 16, 1920, 1080))
  assert.ok(beer('NVIDIA GeForce RTX 5060 Ti', 'blackwell', 16, 1920, 1080))
  assert.ok(beer('NVIDIA GeForce RTX 5070 Ti', 'blackwell', 16, 2560, 1440))
  assert.ok(beer('NVIDIA GeForce RTX 4070', 'ada', 12, 1920, 1080))
  // Too slow at this size, too old, too small, another maker, unknown.
  assert.ok(!beer('NVIDIA GeForce RTX 4070', 'ada', 12, 2560, 1440))
  assert.ok(!beer('NVIDIA GeForce RTX 3090', 'ampere', 24, 1920, 1080))
  assert.ok(!beer('NVIDIA GeForce RTX 4060', 'ada', 8, 1920, 1080))
  assert.ok(!beer('NVIDIA GeForce RTX 4050 Laptop GPU', 'ada', 5.78, 1920, 1080))
  assert.ok(!beer('AMD Radeon RX 9070 XT', 'rdna4', 16, 1920, 1080))
  assert.ok(!beer('Some new card', 'blackwell', 24, 1920, 1080))
  // At 4K the engine can run its rays in the Performance mode alone.
  assert.ok(beer('NVIDIA GeForce RTX 5090', 'blackwell', 32, 3840, 2160))
  assert.ok(!beer('NVIDIA GeForce RTX 5070 Ti', 'blackwell', 16, 3840, 2160))
  const app = pc('NVIDIA GeForce RTX 4080', 'ada', 16, 1920, 1080)
  app.pick('quality')
  assert.equal(app.preset(), 'quality')
  // Switched off by hand it stays off, and Quality stays Quality.
  app.values.raw_reflections = 'off'
  assert.equal(app.preset(), 'quality')
  const next = app.pick('balanced')
  assert.ok(!('raw_reflections' in next))
  assert.equal(next.ray_reconstruction, 'default')
  // PS5 Pro has Ray Reconstruction of its own and is left alone.
  app.applyConsoleProfile('ps5-pro')
  assert.ok(!('raw_reflections' in app.pick('quality')))
  assert.equal(app.values.ray_reconstruction, 'on')
})

test('Quality takes Series X where the card has the memory and the speed, and gives it back', () => {
  for (const [gpu, arch, gb, w, h, console, mode] of [
    ['NVIDIA GeForce RTX 4050 Laptop GPU', 'ada', 5.78, 1920, 1080, 'series-s', 'quality'],
    ['NVIDIA GeForce RTX 4060', 'ada', 8, 1920, 1080, 'series-s', 'quality'],
    ['NVIDIA GeForce RTX 3060', 'ampere', 12, 1920, 1080, 'series-s', 'quality'],
    ['NVIDIA GeForce RTX 4070', 'ada', 12, 1920, 1080, 'series-x', 'quality'],
    ['NVIDIA GeForce RTX 4070', 'ada', 12, 2560, 1440, 'series-s', 'quality'],
    ['NVIDIA GeForce RTX 5070 Ti', 'blackwell', 16, 2560, 1440, 'series-x', 'quality'],
    // 4K: what the card can do of it, or the 1440p of Series S.
    ['NVIDIA GeForce RTX 4070', 'ada', 12, 3840, 2160, 'series-s', 'quality'],
    ['NVIDIA GeForce RTX 5070 Ti', 'blackwell', 16, 3840, 2160, 'series-x', 'performance'],
    ['AMD Radeon RX 7900 XTX', 'rdna3', 24, 3840, 2160, 'series-x', 'performance'],
    ['Some new card', 'unknown', 24, 1920, 1080, 'series-s', 'quality'],
  ]) {
    const app = pc(gpu, arch, gb, w, h)
    assert.equal(app.pick('quality').upscaler_mode, mode, gpu + ' ' + h)
    assert.equal(app.config.launch.console, console, gpu + ' ' + h)
    assert.equal(app.preset(), 'quality')
    // It belongs to Quality. Undo goes back whole.
    app.undoGraphicsPreset()
    assert.equal(app.config.launch.console, 'series-s')
    app.pick('quality')
    app.pick('performance')
    assert.equal(app.config.launch.console, 'series-s', gpu + ' ' + h)
    assert.equal(app.preset(), 'performance')
  }
  // Picked by hand it stays, on any card and with any preset.
  const app = pc('NVIDIA GeForce RTX 4060', 'ada', 8, 1920, 1080)
  app.applyConsoleProfile('series-x')
  for (const id of ['quality', 'balanced', 'max-fps']) {
    app.pick(id)
    assert.equal(app.config.launch.console, 'series-x', id)
  }
  // Back on Series S by hand, Quality stays Quality and is not left with a mode made for 4K.
  const large = pc('NVIDIA GeForce RTX 5070 Ti', 'blackwell', 16, 3840, 2160)
  large.pick('quality')
  large.applyConsoleProfile('series-s')
  assert.equal(large.values.upscaler_mode, 'quality')
  assert.equal(large.preset(), 'quality')
})

test('PS5 Pro brings a whole picture with it, from Low VRAM and from every other preset', () => {
  for (const id of ['low-vram', 'max-fps', 'performance', 'balanced', 'quality']) {
    const app = pc('NVIDIA GeForce RTX 4050 Laptop GPU', 'ada', 5.78, 1920, 1080, 12)
    app.config.launch.resolution = 'default'
    app.pick(id)
    const before = { launch: { ...app.config.launch }, values: { ...app.values } }
    app.values.frame_generation = 'off'
    app.applyConsoleProfile('ps5-pro')
    assert.equal(app.activeConsoleProfile(), 'ps5-pro', id)
    assert.equal(app.preset(), 'quality', id)
    assert.equal(app.values.upscaler_mode, 'quality', id)
    assert.equal(app.values.texture_detail, '1 level down', id)
    // Every detail of the console is in force, also where Low VRAM or Quality had set its own.
    const pro = app.writes.at(-1)
    for (const [key, value] of [['bvh_quality', 'ultra'], ['directional_shadow_quality', 'high'], ['texture_quality', 'high'],
      ['vehicle_max_texture_quality', 'ultra'], ['ray_reconstruction', 'on']]) {
      assert.equal(app.settingValue(key), value, id + ' ' + key)
      assert.equal(pro[key], value)
    }
    // Nothing of Low VRAM is left behind it.
    assert.deepEqual([!!app.config.launch.lowVram, app.config.launch.resolution, app.config.launch.cardBudget ?? null], [false, 'default', null], id)
    assert.equal(app.settingValue('lod_scale'), 'default')
    assert.equal(app.values.frame_generation, 'off', 'frame generation stays the choice of the player')
    app.undoGraphicsPreset()
    app.values.frame_generation = before.values.frame_generation
    assert.deepEqual({ ...app.values }, before.values, id)
    assert.equal(app.config.launch.resolution, before.launch.resolution)
    assert.equal(!!app.config.launch.lowVram, id === 'low-vram')
  }
  // With Beer RR where Quality has it.
  const app = pc('NVIDIA GeForce RTX 4080', 'ada', 16, 1920, 1080)
  app.applyConsoleProfile('ps5-pro')
  assert.equal(app.values.raw_reflections, 'on')
  // Quality has it on this card without PS5 Pro as well.
  app.applyConsoleProfile('series-x')
  assert.equal(app.values.raw_reflections, 'on')
  app.applyConsoleProfile('ps5-pro')
  app.pick('balanced')
  app.applyConsoleProfile('series-x')
  assert.equal(app.settingValue('raw_reflections'), 'default')
  assert.equal(app.settingValue('ray_reconstruction'), 'default')
})

test('no way through the presets and consoles leaves anything behind', () => {
  const ids = ['low-vram', 'max-fps', 'performance', 'balanced', 'quality']
  const consoles = ['series-s', 'series-x', 'ps5-pro']
  const steps = [...ids, ...consoles]
  for (const [gpu, arch, gb, threads] of [
    ['NVIDIA GeForce RTX 4050 Laptop GPU', 'ada', 5.78, 12], ['NVIDIA GeForce RTX 4080', 'ada', 16, 16], ['AMD Radeon RX 9070 XT', 'rdna4', 16, 16],
  ]) {
    const start = () => {
      const app = pc(gpu, arch, gb, 1920, 1080, threads)
      app.values = { reflex: 'on', frame_rate: '30' }
      app.packages = [{ id: 'streamline', status: 'Verified' }]
      return app
    }
    const step = (app, id) => ids.includes(id) ? app.applyGraphicsPreset(id) : app.applyConsoleProfile(id)
    // What is saved, where a missing setting and "default" are one, and the launch options that differ from the defaults.
    const saved = app => {
      const values = Object.fromEntries(Object.entries(app.values).filter(([, value]) => value !== 'default').sort())
      const { console, resolution, lowVram, streamBudget, cardBudget, keptMipsMb } = app.config.launch
      return JSON.stringify([values, console, resolution, !!lowVram, streamBudget ?? null, cardBudget ?? null, keptMipsMb ?? null])
    }
    for (const last of ids) {
      const clean = start()
      step(clean, last)
      const wanted = saved(clean)
      for (const a of steps) for (const b of steps) for (const c of last === 'low-vram' ? steps : ['series-s']) {
        const app = start()
        for (const id of [a, b, c, last]) step(app, id)
        assert.equal(saved(app), wanted, gpu + ': ' + [a, b, c, last].join(' > '))
      }
    }
    // Back from PS5 Pro to a plain console: as if it had never been picked, with the preset's own detail for
    // the card. It brings the picture of Quality, and a preset picked on top of it brings its own.
    const plain = app => {
      for (const key of ['frame_generation', 'frame_generator']) delete app.values[key]
      return saved(app)
    }
    const walk = way => {
      const app = start()
      for (const id of way) step(app, id)
      return plain(app)
    }
    for (const console of ['series-s', 'series-x']) {
      for (const id of ids) {
        assert.equal(walk([id, 'ps5-pro', console]), walk(['quality', console]), gpu + ': ' + id + ' > ps5-pro > ' + console)
        if (id === 'low-vram') continue // It is no longer PS5 Pro then.
        assert.equal(walk(['ps5-pro', id, console]), walk([id, console]), gpu + ': ps5-pro > ' + id + ' > ' + console)
      }
    }
  }
})

test('back from PS5 Pro what the player changed stays, and Beer RR does not come without Ray Reconstruction', () => {
  const app = pc('NVIDIA GeForce RTX 4080', 'ada', 16, 1920, 1080)
  app.applyConsoleProfile('ps5-pro')
  Object.assign(app.values, { ray_reconstruction: 'off', reflection_quality: 'ultra' })
  app.applyConsoleProfile('series-x')
  assert.equal(app.values.ray_reconstruction, 'off')
  assert.equal(app.settingValue('raw_reflections'), 'default')
  assert.equal(app.values.reflection_quality, 'ultra')
  assert.equal(app.values.water_quality, 'high')
  assert.equal(app.preset(), 'quality')
})

test('Series X takes the place of Low VRAM whole', () => {
  const app = pc('NVIDIA GeForce RTX 4050 Laptop GPU', 'ada', 5.78, 1920, 1080, 12)
  app.pick('low-vram')
  app.applyConsoleProfile('series-x')
  assert.deepEqual([app.config.launch.console, app.config.launch.lowVram, app.config.launch.resolution], ['series-x', false, 'default'])
  assert.equal(app.values.upscaler_mode, 'quality')
  assert.equal(app.preset(), 'balanced')
  app.pick('low-vram')
  assert.equal(app.config.launch.console, 'series-s')
  assert.equal(app.preset(), 'low-vram')
})

test('Balanced has more detail the larger the card, one step behind Quality', () => {
  const detail = (gb, id, height = 1080) => {
    const app = pc('NVIDIA GeForce RTX 3090', 'ampere', gb, height * 16 / 9, height)
    if (height > 1440) app.config.launch.console = 'series-x'
    return Object.keys(app.graphicsPresets().find(item => item.id === id).detail).length
  }
  const sizes = [8, 10, 12, 16, 24]
  assert.deepEqual(sizes.map(gb => detail(gb, 'balanced')), [0, 1, 2, 4, 7])
  assert.deepEqual(sizes.map(gb => detail(gb, 'quality')), [1, 2, 4, 8, 8])
  assert.deepEqual(sizes.map(gb => detail(gb, 'performance')), [0, 0, 0, 0, 0])
  // No speed left at this size: what costs next to nothing.
  assert.equal(detail(24, 'balanced', 2160), 1)
  const app = pc('NVIDIA GeForce RTX 3080', 'ampere', 10, 1920, 1080)
  assert.equal(app.presetHint(app.graphicsPresets()[3]), 'Best mix of sharpness and FPS for your 10 GB card.')
})

test('no page shows a preset line without filling in the size of the card', () => {
  for (const file of modules) assert.doesNotMatch(file.text, /\btx?\([^()]*\.hint\b/, file.fileName)
})

test('Max FPS names the memory of this card', () => {
  for (const [gb, text] of [[5.78, '6 GB'], [7.996, '8 GB'], [10, '10 GB'], [11.99, '12 GB'], [15.99, '16 GB'], [23.99, '24 GB']]) {
    const app = pc('Card', 'ada', gb, 1920, 1080)
    assert.equal(app.presetHint(app.graphicsPresets()[1]), 'Highest FPS for ' + text + ' GPUs. Softer image.')
    assert.match(app.renderPresetRow(), new RegExp('title="Highest FPS for ' + text))
  }
  const app = pc(null, 'unknown', 0, 1920, 1080)
  assert.equal(app.presetHint(app.graphicsPresets()[1]), 'Highest FPS. Softer image.')
})

test('Low VRAM keeps the texture bias of the title, sharpens more, and leaving it undoes both', () => {
  const app = fixture('ada')
  app.boot = { defaultLaunch: { mipBias: null, cardBudget: null, streamBudget: null, keptMipsMb: null, resolution: 'default', console: 'series-s' } }
  app.applyGraphicsPreset('low-vram')
  assert.equal(app.config.launch.mipBias, null)
  assert.equal(app.config.launch.cardBudget, 5300)
  assert.equal(app.values.upscaler_sharpening, '0.3')
  assert.equal(app.values.upscaler_mode, 'performance')
  assert.equal(app.values.rt_directional_shadows, 'medium')
  assert.equal(app.values.tex_lod_scale_global, '0.5')
  assert.equal(app.graphicsPresets().find(app.matchesPreset).id, 'low-vram')
  app.config.launch.mipBias = -0.5
  assert.equal(app.graphicsPresets().find(app.matchesPreset), undefined)
  app.config.launch.mipBias = null
  app.applyGraphicsPreset('max-fps')
  assert.equal(app.config.launch.cardBudget, null)
  assert.equal(app.settingValue('upscaler_sharpening'), 'default')
})

test('Series S and X switches and Undo only change the console, preserving custom detail, RR and Reflex', () => {
  const app = fixture()
  Object.assign(app.values, {
    bvh_quality: 'high', tree_tessellation_enabled: 'on', ray_reconstruction: 'on', reflex: 'boost',
  })
  const values = { ...app.values }
  const launch = { ...app.config.launch }
  for (const console of ['series-x', 'series-s']) {
    app.applyConsoleProfile(console)
    assert.deepEqual(app.config.launch, { ...launch, console })
    assert.deepEqual(app.values, values)
  }
  app.values.reflex = 'off'
  app.undoGraphicsPreset()
  assert.equal(app.activeConsoleProfile(), 'series-x')
  assert.deepEqual(app.values, { ...values, reflex: 'off' })
  assert.equal(app.writes.length, 0)
})

test('downgrading customized Pro removes each unchanged override and preserves personal choices', () => {
  for (const id of ['series-x', 'series-s']) {
    const app = fixture()
    app.tab = 'Settings'
    app.applyConsoleProfile('ps5-pro')
    const pro = consoleDetail(app.writes[0])
    const custom = { bvh_quality: 'high', reflex: 'off', ray_reconstruction: 'off' }
    Object.assign(app.values, custom)
    assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    app.applyConsoleProfile(id)
    assert.equal(app.activeConsoleProfile(), id)
    for (const key of Object.keys(pro)) {
      assert.equal(app.settingValue(key), custom[key] ?? 'default', key)
      assert.equal(key in app.writes.at(-1), !(key in custom), key)
    }
    assert.doesNotMatch(app.fields(['console', 'preset']), /undo-preset/)
  }
})

test('Radeon treats imported DLSS generation as Auto, limits it to 2× and keeps the saved preference for Undo', () => {
  const app = fixture('rdna3')
  app.hardware.vendorId = 0x1002
  app.packages = ['fsr', 'streamline', 'mfg'].map(id => ({ id, status: 'Missing' }))
  Object.assign(app.values, { frame_generator: 'dlss', frame_generation: '4x', upscaler: 'off' })
  assert.equal(app.settingValue('frame_generator'), 'default')
  assert.equal(app.isTitleModified('frame_generator'), true)
  const options = app.frameGenerationOptions()
  assert.deepEqual(options.filter(o => o.disabled).map(o => o.value), ['3x', '4x'])
  const render = (key, choices) => app.renderSegmentedHtml('setting', key, app.settingValue(key), choices)
  assert.match(render('frame_generation', options), /data-seg-value="2x"\s+aria-checked="true"/)
  assert.match(render('frame_generator', segmentedTitleControls.frame_generator), /data-seg-value="default"\s+aria-checked="true"/)
  assert.deepEqual(Array.from(app.selectedRuntimes().recommended, pkg => pkg.id), ['fsr'])
  assert.match(app.frameGeneratorNotes('frame_generator').info[0], /FSR Frame Generation supports 2× only/)
  assert.equal(app.selectedFrameGenProvider(), 'none')
  app.applyGraphicsPreset('balanced')
  app.undoGraphicsPreset()
  assert.equal(app.values.frame_generator, 'dlss')
  assert.equal(app.values.frame_generation, '4x')
})

test('Recommended settings clear Pro when switching to Series S and preserve ordinary Series X tweaks', async () => {
  for (const pro of [true, false]) {
    const app = fixture()
    app.tab = 'System'
    app.setupResults = {}
    app.renderPane = () => {}
    let cleared = false
    app.clearTrimUndo = () => { cleared = true }
    app.applyConsoleProfile(pro ? 'ps5-pro' : 'series-x')
    if (!pro) Object.assign(app.values, { bvh_quality: 'high', ray_reconstruction: 'on', reflex: 'boost' })
    app.hardware.vramBytes = 8 * 2 ** 30
    assert.equal(await app.applySetupFix('preset'), true)
    assert.equal(cleared, true)
    assert.equal(app.activeConsoleProfile(), 'series-s')
    assert.equal(app.settingValue('bvh_quality'), pro ? 'default' : 'high')
    assert.equal(app.settingValue('ray_reconstruction'), pro ? 'default' : 'on')
    assert.equal(app.settingValue('reflex'), pro ? 'on' : 'boost')
    assert.equal(app.writes.length, pro ? 2 : 0)
    if (pro) assert.deepEqual(Object.keys(app.writes[1]).sort(), Object.keys(consoleDetail(app.writes[0])).sort())
  }
})

test('smart 2x requires verified runtimes for older RTX, respects Linux pins and never unlocks Blackwell or AMD', () => {
  for (const arch of ['turing', 'ampere', 'ada', 'blackwell', 'rdna3']) {
    const app = fixture(arch)
    for (const status of ['Missing', 'Verified']) {
      app.packages = [{ id: 'streamline', status: 'Verified' }, { id: 'mfg', status }]
      const fg = app.smartFrameGeneration()
      const unlock = status === 'Verified' && ['turing', 'ampere'].includes(arch)
      assert.equal(fg.launch.useMfgUnlocker, unlock)
      assert.equal(fg.settings.frame_generator, unlock || ['ada', 'blackwell'].includes(arch) ? 'dlss' : 'fsr')
    }
    const off = app.smartFrameGeneration(false)
    assert.ok(!('useMfgUnlocker' in off.launch), 'turning frame generation off keeps the unlocker ready for F10')
    assert.equal(off.settings.frame_generation, 'default')
    app.config.linux = { pins: { upscaler: 'fsr', upscaler_mode: 'balanced', frame_generation: 'off' } }
    app.applyGraphicsPreset('quality')
    for (const key of Object.keys(app.config.linux.pins)) assert.ok(!(key in app.writes[0]))
    assert.equal(app.config.launch.useMfgUnlocker, false)
    assert.equal(app.graphicsPresets().find(app.matchesPreset).id, 'quality')
    assert.match(app.graphicsSummary(), /FSR Balanced.*1920×1080/)
  }
})

test('smart presets use Streamline and preserve neural rendering when choosing 2x', () => {
  for (const arch of ['turing', 'ampere', 'ada', 'blackwell', 'rdna3', 'unknown']) {
    const app = fixture(arch)
    app.values.neural_rendering = 'on'
    app.config.launch.useMfgUnlocker = true
    app.packages = [{ id: 'mfg', status: 'Verified' }]
    for (const mode of ['off', 'm-int8', 'auto-performance']) {
      app.config.launch.dlssInt8 = mode
      app.packages = app.packages.filter(pkg => pkg.id !== 'streamline')
      assert.equal(app.smartFrameGeneration().settings.frame_generator, 'fsr')
      app.packages.push({ id: 'streamline', status: 'Verified' })
      const native = ['ada', 'blackwell'].includes(arch)
      const int8 = ['turing', 'ampere'].includes(arch) && mode !== 'off'
      const fg = app.smartFrameGeneration()
      assert.equal(fg.settings.frame_generator, native || int8 ? 'dlss' : 'fsr', arch + mode)
      assert.equal(fg.settings.frame_generation, '2x')
      assert.equal(fg.launch.useMfgUnlocker, false)
      app.applyGraphicsPreset('balanced')
      assert.equal(app.config.launch.useMfgUnlocker, false)
      assert.equal(app.values.neural_rendering, 'on')
      assert.doesNotMatch(app.neuralRenderingWarning(), /openNR/)
    }
  }
})

test('Play warns about a manual DLSS conflict before launch and clears it at native 2x', () => {
  const app = fixture('ada')
  Object.assign(app.values, { neural_rendering: 'on', frame_generation: '3x' })
  assert.match(app.neuralRenderingWarning(), /role="note".*openNR.*GPU hang/s)
  app.values.frame_generation = '2x'
  app.config.launch.useMfgUnlocker = true
  assert.doesNotMatch(app.neuralRenderingWarning(), /openNR/)
})

test('Graphics shows the active preset, gated Pro and a profile-scoped one-step Undo', () => {
  const app = fixture()
  const html = app.fields(['preset','console'])
  assert.match(html, /Quality preset.*Console profile/s)
  assert.match(html, /data-profile="balanced"/)
  assert.doesNotMatch(app.renderPresetRow(), /aria-checked="true"/)
  assert.match(app.defaultResolutionLabel(), /Auto \(1920x1080\)/)
  const { displayWidth, displayHeight } = app.hardware
  Object.assign(app.hardware, { displayWidth: 3840, displayHeight: 1600 })
  app.config.launch.ultrawide = true
  assert.match(app.defaultResolutionLabel(), /Auto \(3840x1600\)/)
  app.config.launch.ultrawide = false
  assert.doesNotMatch(app.defaultResolutionLabel(), /3840x1600/)
  Object.assign(app.hardware, { displayWidth, displayHeight })
  const choices = [...html.matchAll(/data-seg-key="console" data-seg-value="([^"]+)"/g)].map(m => m[1])
  assert.deepEqual(choices, ['series-s', 'series-x', 'ps5-pro'])
  assert.deepEqual(segmentedTitleControls.frame_generation.map(o => o.value), ['default', '2x', '3x', '4x'])
  assert.deepEqual(segmentedTitleControls.frame_rate.map(o => o.value), ['default', '20', '30', '40', '60', '120'])
  app.hardware.vramBytes = 11.49 * 2 ** 30
  assert.doesNotMatch(app.renderConsoleProfileControl(), /data-seg-value="ps5-pro"[^>]*disabled/)
  assert.doesNotMatch(app.renderConsoleProfileControl(), /quick-hint/)
  app.applyConsoleProfile('ps5-pro')
  assert.equal(app.activeConsoleProfile(), 'ps5-pro')
  assert.match(app.renderConsoleProfileControl(), /quick-hint reason">Needs 12 GB VRAM/)
  assert.match(app.fields(['console']), /quick-hint reason">Needs 12 GB VRAM/)
  app.hardware.vramBytes = 12 * 2 ** 30
  assert.doesNotMatch(app.renderConsoleProfileControl(), /Needs 12 GB VRAM/)
  app.hardware.vramBytes = 0
  assert.doesNotMatch(app.renderConsoleProfileControl(), /Needs 12 GB VRAM/)
  app.hardware.vramBytes = 8 * 2 ** 30
  assert.match(app.renderConsoleProfileControl(), /quick-hint reason">Needs 12 GB VRAM/)
  assert.equal(app.config.activeProfile, 'Mine')
  app.applyGraphicsPreset('performance')
  app.config.launch.resolution = '1280x720'
  Object.assign(app.values, { frame_rate: '60', hdr: 'off', motion_blur: 'off', depth_of_field: 'on', frame_generation: 'off' })
  assert.equal(app.graphicsPresets().find(app.matchesPreset).id, 'performance')
  app.values.draw_scale = '90%'
  assert.doesNotMatch(app.renderPresetRow(), /aria-checked="true"/)
  assert.match(app.renderPresetRow(), /undo-preset/)
  app.config.activeProfile = 'Other'
  app.undoGraphicsPreset()
  assert.equal(app.writes.length, 2)
  app.config.activeProfile = 'Mine'
  app.undoGraphicsPreset()
  app.undoGraphicsPreset()
  assert.equal(app.writes.length, 3)
  assert.equal(app.activeConsoleProfile(), 'ps5-pro')
  assert.equal(app.values.frame_rate, '60')
  assert.equal(app.config.launch.resolution, '1280x720')
  assert.doesNotMatch(app.renderPresetRow(), /undo-preset/)
})

test('console switch and Undo leave Quality, independent frame generation, and the 8 GB default intact', () => {
  const app = fixture()
  app.hardware.vramBytes = 8 * 2 ** 30
  app.applyGraphicsPreset('quality')
  assert.equal(app.activeConsoleProfile(), 'series-s')
  assert.equal(app.config.launch.console, 'series-s')
  app.hardware.vramBytes = 12 * 2 ** 30
  app.tab = 'Settings'
  app.applyConsoleProfile('ps5-pro')
  assert.match(app.fields(['console']), /data-seg-value="ps5-pro"\s+aria-checked="true".*undo-preset/s)
  app.values.frame_generation = 'off'
  app.undoGraphicsPreset()
  assert.equal(app.activeConsoleProfile(), 'series-s')
  assert.equal(app.settingValue('tree_tessellation_enabled'), 'default')
  assert.equal(app.values.frame_generation, 'off')
  assert.equal(app.graphicsPresets().find(app.matchesPreset).id, 'quality')
  app.applyConsoleProfile('ps5-pro')
  app.values.ray_reconstruction = 'off'
  assert.equal(app.activeConsoleProfile(), 'ps5-pro')
  app.values.tree_tessellation_enabled = 'on'
  assert.equal(app.activeConsoleProfile(), 'ps5-pro')
  app.values.upscaler = 'fsr'
  app.applyConsoleProfile('series-s')
  assert.equal(app.settingValue('tree_tessellation_enabled'), 'on')
  assert.equal(app.settingValue('ray_reconstruction'), 'off')
  assert.equal(app.settingValue('reflex'), 'default')
  app.applyConsoleProfile('ps5-pro')
  assert.match(app.fields(['console']), /undo-preset/)
  // Its picture has DLSS, and DLSS goes with Reflex.
  assert.equal(app.values.upscaler, 'dlss')
  app.applyConsoleProfile('series-s')
  assert.equal(app.settingValue('reflex'), 'on')
  assert.doesNotMatch(app.fields(['console']), /undo-preset/)
  app.applyConsoleProfile('series-x')
  assert.doesNotMatch(app.fields(['console']), /undo-preset/)
})

test('INT8 install is offered once when DLSS uses it for both upscaling and frame generation', () => {
  const app = fixture('ampere')
  app.config.launch.dlssInt8 = 'auto-precision'
  app.packages = [{ id: 'dlss-int8', status: 'Missing' }]
  assert.match(app.renderDlssRuntimeCallouts(), /data-runtime="dlss-int8"/)
  app.values.frame_generation = '2x'
  assert.equal(app.renderDlssRuntimeCallouts(), '')
  assert.ok(app.dlssFgStackState().missingIds.includes('dlss-int8'))
  app.values.frame_generator = 'fsr'
  assert.match(app.renderDlssRuntimeCallouts(), /data-runtime="dlss-int8"/)
})

test('experimental reset keeps curated Pro controls and targeted runtime installs track the GPU', () => {
  for (const arch of ['blackwell', 'ada']) {
    const app = fixture(arch)
    app.applyConsoleProfile('ps5-pro')
    app.values.lod_scale = '2'
    assert.equal(app.experimentalOverrides().length, 1)
    app.resetExperimental()
    assert.equal(app.activeConsoleProfile(), 'ps5-pro')
    app.values.neural_rendering = 'on'
    app.values.frame_warp = 'on'
    app.packages = ['dlss-nr', 'dlss-nr-compat', 'dlss-latewarp'].map(id => ({ id, status: 'Missing' }))
    const html = app.renderDlssRuntimeCallouts()
    assert.match(html, /Install Neural Rendering/)
    assert.doesNotMatch(html, /DLSS 5/)
    assert.ok(html.includes('data-runtime="' + (arch === 'blackwell' ? 'dlss-nr' : 'dlss-nr-compat') + '"'))
    assert.equal(html.match(/data-runtime=/g).length, 2)
    assert.match(html, /data-runtime="dlss-latewarp"/)
    for (const pkg of app.packages) pkg.status = 'Verified'
    assert.equal(app.renderDlssRuntimeCallouts(), '')
  }
})

test('Graphics distinguishes queued, installing and manual DLSS and updates only the progress text', () => {
  const s = fixture()
  s.tab = 'Settings'
  s.packages = [{ id: 'dlss', status: 'Missing' }]
  s.runtimeAuto = { manages: () => true, queuedIds: [] }
  assert.equal(s.renderDlssRuntimeCallouts(), '')
  s.runtimeAuto.queuedIds.push('dlss')
  s.runtimeProgress = { id: 'sdl', bytes: 4, total: 5 }
  assert.match(s.renderDlssRuntimeCallouts(), /Installing DLSS…/)
  assert.doesNotMatch(s.renderDlssRuntimeCallouts(), /button|80%/)
  s.runtimeProgress = { id: 'dlss', bytes: 52, total: 100 }
  assert.match(s.renderDlssRuntimeCallouts(), /data-runtime-percent="dlss">52%/)
  const slot = { dataset: { runtimePercent: 'dlss' } }
  s.document = { querySelectorAll: () => [slot] }
  s.runtimeProgress.bytes = 73
  s.drawRuntimeProgress()
  assert.equal(slot.textContent, '73%')
  s.runtimeProgress = undefined
  s.runtimeAuto = { manages: () => false, queuedIds: [] }
  assert.match(s.renderDlssRuntimeCallouts(), /data-runtime="dlss"/)
})
