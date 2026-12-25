import assert from 'node:assert/strict'
import test from 'node:test'
import { cardGigabytes, gpuSpeed, presetReach, presetTextures, smallCard } from '../src/preset-fit.ts'

test('a card is found by its name, laptops are slower and unknown names have no speed', () => {
  assert.equal(gpuSpeed('NVIDIA GeForce RTX 3060'), 1)
  assert.equal(gpuSpeed('NVIDIA GeForce RTX 4070 Ti SUPER'), 2.5)
  assert.equal(gpuSpeed('NVIDIA GeForce RTX 4070 SUPER'), 2.2)
  assert.equal(gpuSpeed('NVIDIA GeForce RTX 4080 Laptop GPU'), 2.25)
  assert.equal(gpuSpeed('AMD Radeon RX 7900 XTX'), 3.1)
  assert.equal(gpuSpeed('AMD Radeon RX 7800 XT'), 2.05)
  assert.equal(gpuSpeed('Intel(R) Arc(TM) B580 Graphics'), 1.2)
  assert.equal(gpuSpeed('Radeon RX 7900 GRE'), 2.2)
  for (const name of ['AMD Radeon(TM) Graphics', 'NVIDIA GeForce RTX 6090', 'NVIDIA GeForce GTX 1660', '', null, undefined]) assert.equal(gpuSpeed(name), undefined, String(name))
})

test('memory is named as on the box', () => {
  for (const [mib, size] of [[5920, 6], [8188, 8], [10240, 10], [11264, 11], [12282, 12], [16376, 16], [24564, 24]]) {
    assert.equal(cardGigabytes({ vramBytes: mib * 2 ** 20 }), size)
  }
  assert.equal(cardGigabytes({ vramBytes: 0 }), undefined)
  assert.equal(cardGigabytes(undefined), undefined)
})

test('distance and crowds follow the processor, textures follow the memory', () => {
  assert.deepEqual(presetReach('quality', { logicalCores: 24 }), ['100%', '100%'])
  assert.deepEqual(presetReach('quality', { logicalCores: 12 }), ['80%', '75%'])
  assert.deepEqual(presetReach('quality', { logicalCores: 8 }), ['70%', '50%'])
  assert.deepEqual(presetReach('quality', undefined), ['100%', '100%'])
  const card = gb => ({ vramBytes: gb * 2 ** 30 })
  assert.ok(smallCard(card(6)) && !smallCard(card(8)) && !smallCard(undefined))
  assert.deepEqual([6, 8, 12].map(gb => presetTextures('quality', card(gb))), ['1 level down', 'full', 'full'])
  assert.deepEqual([6, 8, 12].map(gb => presetTextures('performance', card(gb))), ['2 levels down', 'full', 'full'])
  assert.deepEqual([6, 8, 12].map(gb => presetTextures('max-fps', card(gb))), ['2 levels down', '1 level down', 'full'])
})
