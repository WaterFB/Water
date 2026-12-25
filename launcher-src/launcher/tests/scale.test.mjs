import assert from 'node:assert/strict'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { launcherScript, statements } from './launcher-source.mjs'

const fn = statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === 'computeAutoUiZoom')
assert.ok(fn, 'computeAutoUiZoom declaration found')
const printer = ts.createPrinter()
const source = ts.transpileModule(
  printer.printNode(ts.EmitHint.Unspecified, fn, fn.getSourceFile()),
  { compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.None } },
).outputText
const computeAutoUiZoom = runInNewContext(`(() => { ${source}; return computeAutoUiZoom })()`)

test('auto UI zoom scales cleanly across compact, default, 1080p, 1440p and 4K windows', () => {
  // Compact / 720p / 768p shrinks proportionally down to 0.85
  assert.equal(computeAutoUiZoom(1000, 640, 1), 0.9)
  assert.equal(computeAutoUiZoom(820, 560, 1), 0.85)
  // Default 1040x700 stays exact 1:1 across OS DPI factors
  assert.equal(computeAutoUiZoom(1040, 700, 1), 1)
  assert.equal(computeAutoUiZoom(1560, 1050, 1.5), 1)
  // Maximized 1080p gets a gentle 1.10 bump (not 1.50)
  assert.equal(computeAutoUiZoom(1920, 1040, 1), 1.1)
  // Maximized 1440p (or 4K @ 150% OS scale) gets 1.25
  assert.equal(computeAutoUiZoom(2560, 1400, 1), 1.25)
  assert.equal(computeAutoUiZoom(3840, 2100, 1.5), 1.25)
  // Maximized 4K @ 100% caps cleanly at 1.35
  assert.equal(computeAutoUiZoom(3840, 2100, 1), 1.35)
  // Invalid inputs safely fall back to 1
  assert.equal(computeAutoUiZoom(0, 0, 1), 1)
  assert.equal(computeAutoUiZoom(1040, 700, 0), 1)
})
