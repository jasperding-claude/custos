import assert from 'node:assert/strict'
import test from 'node:test'
import { decide } from './retry-macos.mjs'

const run = { status: 'completed', run_attempt: 1 }
const macos = (extra) => [
  { id: 1, name: 'lint', conclusion: 'success' },
  { id: 2, name: 'test-macos', conclusion: 'cancelled', runner_name: '', ...extra },
]

test('没有分到机器时只重跑 macOS 测试', () => {
  assert.equal(decide(run, macos()).job, 2)
  assert.equal(decide(run, macos({ conclusion: 'abandoned', runner_name: null })).job, 2)
})

test('已有结果或人为取消时不重跑', () => {
  assert.equal(decide(run, macos({ conclusion: 'success' })).job, undefined)
  assert.equal(decide(run, macos({ conclusion: 'failure' })).job, undefined)
  assert.equal(decide(run, macos({ runner_name: 'GitHub Actions 1' })).job, undefined)
})

test('仍在运行、没有 macOS 测试或达到上限时不重跑', () => {
  assert.equal(decide({ ...run, status: 'in_progress' }, macos()).job, undefined)
  assert.equal(decide(run, []).job, undefined)
  assert.equal(decide(undefined, []).job, undefined)
  assert.equal(decide({ ...run, run_attempt: 24 }, macos()).job, undefined)
})
