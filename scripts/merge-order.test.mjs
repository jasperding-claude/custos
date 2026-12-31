import assert from 'node:assert/strict'
import test from 'node:test'
import { decide } from './merge-order.mjs'

const open = [{ number: 12 }, { number: 7 }, { number: 9 }]
const pr = (number, extra) => ({ number, base: 'main', behind: 0, ...extra })

test('只有编号最小的可以合并', () => {
  assert.equal(decide(pr(7), open).state, 'success')
  assert.equal(decide(pr(9), open).description, '前面的 PR 还没有合并：#7')
  assert.equal(decide(pr(12), open).description, '前面的 PR 还没有合并：#7、#9')
})

test('前面的合并或关闭后放行', () => {
  assert.equal(decide(pr(12), [{ number: 12 }]).state, 'success')
})

test('必须以最新的 main 为目标', () => {
  assert.equal(decide(pr(7, { base: 'codex/x' }), open).state, 'failure')
  assert.match(decide(pr(7, { behind: 3 }), open).description, /落后 main 3 个提交/)
})

test('列表过长时截断，不超过状态说明的长度限制', () => {
  const many = Array.from({ length: 50 }, (_, i) => ({ number: 1000 + i }))
  const { description } = decide(pr(2000), many)
  assert.ok(description.endsWith('等') && description.length <= 140)
})
