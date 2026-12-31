// @vitest-environment jsdom
import { it, expect, vi } from 'vitest'
import { api, open, root, settle, click, type } from './testWorkspace'
const main = () => root.querySelector('main')!
it('审计筛选到结束分钟末，区分清理、凭据和配置详情，翻页后可返回最新', async () => {
  const items = [
    ['audit.cleaned', 'deleted 8'],
    ['secret.changed', 'password'],
    ['preset.deleted', 'preset 6'],
    ['other', 'private'],
  ].map(([event, detail], id) => ({
    id,
    event,
    detail,
    created_at: 1,
    source: 'user',
    action: null,
    plugin: null,
    risk: null,
    task_id: null,
    connection_id: 1,
    connection_name: null,
    result: 'succeeded',
  }))
  vi.mocked(api.audit).mockRejectedValue(new Error('审计不可用'))
  await open('/audit')
  expect(main().textContent).toContain('审计不可用')
  vi.mocked(api.audit).mockResolvedValue({ items, next: 8 })
  await type('连接', '1')
  await type('动作标识', ' view ')
  const dates = main().querySelectorAll<HTMLInputElement>('input[type=datetime-local]')
  const times = ['2026-04-02T10:00', '2026-04-02T10:30']
  dates.forEach((el, i) => {
    el.value = times[i]
    el.dispatchEvent(new Event('input'))
  })
  await settle()
  for (const text of ['已删除 8 条', '字段 password', '编号 6'])
    expect(main().textContent).toContain(text)
  expect(main().textContent).not.toContain('private')
  await click('更早记录')
  await click('最新记录')
  expect(api.audit).toHaveBeenLastCalledWith(
    expect.objectContaining({
      connection_id: 1,
      action: 'view',
      from: Date.parse(times[0]),
      to: Date.parse(times[1]) + 59999,
      before: undefined,
    }),
  )
})
