// @vitest-environment jsdom
import { it, expect, vi } from 'vitest'
import {
  api,
  catalog,
  open,
  root,
  click,
  field,
  type,
  key,
  settle,
  router,
  saved,
} from './testWorkspace'
import type { Schema } from './api'
const path = '/views/db/live/1'
function view(input_schema: Schema = { type: 'object', properties: {} }, result_view = 'table') {
  const plugin = catalog.plugins[0]
  vi.mocked(api.plugins).mockResolvedValue({
    errors: [],
    plugins: [
      {
        ...plugin,
        metrics: 'metrics',
        views: [{ id: 'live', action: 'view', title: '列表', refresh: 0 }],
        actions: plugin.actions.map((a) =>
          a.id === 'view' ? { ...a, input_schema, result_view } : a,
        ),
      },
    ],
  })
  api.view = vi.fn(async () => ({
    events: [],
    truncated: false,
    output: {
      columns: [{ key: 'n', title: '值' }],
      notes: ['部分结果', 42],
      rows: [{ n: 1, level: 1, actions: [{ id: 'kill', input: { n: 1 } }] }, { n: 2 }],
    },
  }))
}
it('查询条件未填不发送，开关重新查询，层级和比较筛选仅改变显示', async () => {
  view({
    type: 'object',
    properties: { q: { type: 'string' }, slow: { type: 'boolean', title: '慢查询' } },
    required: ['q'],
  })
  await open(path)
  expect(root.textContent).toContain('请填写此项')
  expect(api.view).not.toHaveBeenCalled()
  await type('q', 'db')
  await click('应用条件')
  expect(root.textContent).toContain('部分结果')
  const boxes = root.querySelectorAll<HTMLInputElement>('.live-tools input[type=checkbox]')
  boxes[0].click()
  await settle()
  expect(api.view).toHaveBeenLastCalledWith(
    'db',
    'live',
    1,
    { q: 'db', slow: true },
    expect.anything(),
  )
  expect(field('层级 1')).toBeTruthy()
  boxes[1].click()
  await settle()
  expect(field('层级 1')).toBeNull()
  for (const [query, count] of [
    ['值 < 2', 1],
    ['n <= 2', 2],
    ['n = 2', 1],
  ] as const) {
    await type('筛选', query)
    expect(root.querySelectorAll('.live-grid tbody tr')).toHaveLength(count)
  }
  expect(api.view).toHaveBeenCalledTimes(2)
})
it('未知结构按 JSON 提交，语法错误不刷新', async () => {
  view({ type: 'object' })
  await open(path)
  await click('查询条件')
  vi.mocked(api.view).mockClear()
  await type('JSON 参数', '{')
  await click('应用条件')
  expect(root.textContent).toContain('请输入有效 JSON')
  expect(api.view).not.toHaveBeenCalled()
  await type('JSON 参数', '{"limit":7}')
  await click('应用条件')
  expect(api.view).toHaveBeenCalledWith('db', 'live', 1, { limit: 7 }, expect.anything())
})
it('按键选择和查看行，菜单可关闭，过滤掉原行后禁止操作，后续动作预填参数', async () => {
  view()
  await open(path)
  const [first, second] = root.querySelectorAll<HTMLTableRowElement>('.live-grid tbody tr')
  first.click()
  await settle()
  expect(first.getAttribute('aria-selected')).toBe('true')
  expect(key(first, 'Tab')).toBe(false)
  key(first, 'ArrowDown')
  await settle()
  expect(document.activeElement).toBe(second)
  key(second, 'Enter')
  await settle()
  expect(document.activeElement).toBe(root.querySelector('.row-details'))
  field('关闭行详情').click()
  await settle()
  expect(root.querySelector('.row-details')).toBeNull()
  first.dispatchEvent(new MouseEvent('dblclick'))
  await settle()
  expect(document.activeElement).toBe(root.querySelector('.row-details'))
  const menu = () => root.querySelector('[role=menu]')
  const show = async () => {
    key(first, 'ContextMenu')
    await settle()
    expect(menu()).toBeTruthy()
  }
  await show()
  key(document.activeElement!, 'Escape')
  await settle()
  expect(menu()).toBeNull()
  await show()
  field('筛选').focus()
  await settle()
  expect(menu()).toBeNull()
  await show()
  document.dispatchEvent(new Event('pointerdown'))
  await settle()
  expect(menu()).toBeNull()
  await show()
  await click('行详情')
  expect(document.activeElement).toBe(root.querySelector('.row-details'))
  await show()
  await type('筛选', 'n=2')
  await click('该行已不在列表中 · 关闭')
  expect(menu()).toBeNull()
  await type('筛选', '')
  key(root.querySelector('.live-grid tbody tr')!, 'F10', { shiftKey: true })
  await settle()
  menu()!.querySelector<HTMLButtonElement>('.danger')!.click()
  await settle()
  expect(router.currentRoute.value.path).toBe('/action/db/kill')
  expect(field('编号').value).toBe('1')
  expect(api.create).not.toHaveBeenCalled()
})
it('键值结果显示采集设置入口，待确认改密时引导处理并暂停刷新', async () => {
  view(undefined, 'keyvalue')
  api.view = vi.fn(async () => ({
    events: [],
    truncated: false,
    output: { items: [{ label: '主机', value: 'db1' }] },
  }))
  await open(path)
  expect(root.querySelector('main')?.textContent).toContain('主机')
  expect(root.querySelector('main a')?.getAttribute('href')).toContain('/connections/1/edit')
  saved[0] = { ...saved[0], rotation_task: 8 }
  field('刷新当前视图').click()
  await settle()
  expect(root.querySelector('.live .warn')?.textContent).toContain('已暂停刷新')
  expect(root.querySelector('.live a')?.getAttribute('href')).toContain('/connections/1')
})
it('无效列描述回退到文本展示原始内容', async () => {
  view()
  api.view = vi.fn(async () => ({
    events: [],
    truncated: false,
    output: { columns: [{ key: 'v' }], rows: [{ v: '原始结果' }] },
  }))
  await open(path)
  expect(root.querySelector('main pre')?.textContent).toContain('原始结果')
})
it('根级网络图查询带上新节点，重新展开条件仍可编辑', async () => {
  view({ type: 'object', format: 'custos-topology' })
  await open(path)
  expect(field('新节点地址')).toBeTruthy()
  await type('新节点地址', 'monitor.test')
  await click('添加目标')
  await click('应用条件')
  expect(api.view).toHaveBeenLastCalledWith(
    'db',
    'live',
    1,
    expect.objectContaining({
      nodes: expect.arrayContaining([expect.objectContaining({ address: 'monitor.test' })]),
    }),
    expect.anything(),
  )
  await click('查询条件')
  expect(root.querySelector('.live form')?.textContent).toContain('monitor.test')
})
