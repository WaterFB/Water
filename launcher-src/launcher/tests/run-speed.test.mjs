import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'

function fixture() {
  const saved = new Map()
  const source = readFileSync(new URL('../src/run-speed.ts', import.meta.url), 'utf8').replace(/^import .*$/m, '')
  const code = ts.transpileModule(source, { compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 } }).outputText
  const app = {
    exports: {}, saved,
    state: { hardware: { gpu: 'RTX 4050', logicalCores: 12 }, values: { draw_scale: '40%' }, config: { launch: { console: 'series-s', resolution: 'default' } } },
    localStorage: { getItem: key => saved.get(key) ?? null, setItem: (key, value) => saved.set(key, value) },
  }
  runInNewContext(code, app)
  return app
}
const line = (ms, draws) => `23:11:53.456  INFO larp_gpu::host: ${(1000 / ms).toFixed(1)} fps, ${ms} ms/frame (9.8 ms preparing: copies 0.2 ms 0.2 MB; 0.0 ms on the GPU; 0.1 ms copying back 0.0 MB), ${draws} draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions`

test('a run is measured in the world only, after a minute, by its median', () => {
  const app = fixture()
  const { startRunSpeed, noteRunSpeed, measuredSpeed } = app.exports
  noteRunSpeed(line(50, 5000))
  startRunSpeed()
  for (let i = 0; i < 40; i++) noteRunSpeed(line(8, 300))
  for (let i = 0; i < 11; i++) noteRunSpeed(line(i ? 50 : 900, 5000))
  noteRunSpeed('something else at 60 fps')
  assert.equal(measuredSpeed(), undefined)
  noteRunSpeed(line(50, 5000))
  assert.deepEqual({ ...measuredSpeed() }, { fps: 20, draws: 5000, samples: 12 })
})

test('each set of settings and each PC has its own figure', () => {
  const app = fixture()
  const { startRunSpeed, noteRunSpeed, measuredSpeed } = app.exports
  const play = ms => { startRunSpeed(); for (let i = 0; i < 12; i++) noteRunSpeed(line(ms, 5000)) }
  play(50)
  app.state.values.draw_scale = '80%'
  assert.equal(measuredSpeed(), undefined)
  play(100)
  assert.equal(measuredSpeed().fps, 10)
  app.state.values.draw_scale = '40%'
  assert.equal(measuredSpeed().fps, 20)
  play(40)
  assert.equal(measuredSpeed().fps, 25)
  app.state.hardware = { gpu: 'RTX 4050', logicalCores: 16 }
  assert.equal(measuredSpeed(), undefined)
  app.saved.set('water.run-speed', '{broken')
  assert.equal(measuredSpeed(), undefined)
})
