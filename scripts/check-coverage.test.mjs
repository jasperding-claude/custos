import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { evaluate, parseDiff, parseLcov } from './check-coverage.mjs'

const lcov = (name, hits) =>
  `SF:${name}\n${hits.map((h, i) => `DA:${i + 1},${h}`).join('\n')}\nend_of_record\n`

test('改动的行必须全部覆盖，未改动的旧代码只计入总体', () => {
  const files = parseLcov(lcov('a.rs', [1, 0, 0, 1]))
  const changed = new Map([['a.rs', new Set([1, 3])]])
  assert.deepEqual(evaluate(files, { floor: 50, changed }).problems, [
    'a.rs: 改动的行没有测试覆盖 3',
  ])
  assert.deepEqual(evaluate(files, { floor: 50 }).problems, [])
})

test('低于门槛或降低门槛都失败', () => {
  const files = parseLcov(lcov('a.rs', [1, 0]))
  assert.equal(evaluate(files, { floor: 50.1 }).problems.length, 1)
  assert.equal(evaluate(files, { floor: 50, previous: 60 }).problems.length, 1)
  assert.equal(evaluate(parseLcov(''), { floor: 1 }).problems.length, 1)
})

test('提示新的门槛，全部覆盖后为 100', () => {
  assert.equal(evaluate(parseLcov(lcov('a.rs', [1, 1, 1, 0])), { floor: 50 }).next, 74.8)
  assert.equal(evaluate(parseLcov(lcov('a.rs', [1])), { floor: 50 }).next, 100)
})

test('同一文件多次出现时合并，测试代码不计入', () => {
  const text = lcov('a.rs', [0, 1]) + lcov('a.rs', [1, 0]) + lcov('tests/b.rs', [0])
  assert.deepEqual(
    [...parseLcov(text).get('a.rs')],
    [
      [1, 1],
      [2, 1],
    ],
  )
  assert.equal(parseLcov(text).size, 1)
})

test('从差异中取出新增与修改的行', () => {
  const diff =
    '--- a/x.rs\n+++ b/x.rs\n@@ -1,2 +3,2 @@\n+a\n+b\n@@ -9 +12 @@\n+c\n@@ -20,3 +22,0 @@\n-d\n--- a/y.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-e\n'
  assert.deepEqual([...parseDiff(diff)], [['x.rs', new Set([3, 4, 12])]])
})

test('没有对比基准时只看总体，基准无法读取时失败', () => {
  const dir = mkdtempSync(path.join(tmpdir(), 'coverage-'))
  const report = path.join(dir, 'lcov.info')
  writeFileSync(report, lcov('src/a.ts', [1]))
  const script = fileURLToPath(new URL('check-coverage.mjs', import.meta.url))
  const run = (...base) => spawnSync(process.execPath, [script, 'frontend', report, ...base]).status
  assert.equal(run(), 0)
  assert.equal(run(''), 0)
  assert.equal(run('0'.repeat(40)), 1)
  rmSync(dir, { recursive: true })
})
