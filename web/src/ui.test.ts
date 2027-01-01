// @vitest-environment jsdom
import { afterEach, it, vi, expect } from 'vitest'
import { createApp, h, nextTick, type Component } from 'vue'
import { createMemoryHistory, createRouter } from 'vue-router'
import { createPinia } from 'pinia'
import { ApiError, type Observer, type Task, type Transport } from './api'
import Result from './Result.vue'
import ActionPage from './ActionPage.vue'
import Detail from './Detail.vue'
import Tasks from './Tasks.vue'
import LogView from './LogView.vue'
import Finder from './Finder.vue'
import { http } from './http'
import { transport, useSession } from './session'
import tcp from '../../plugins/netdiag/schemas/tcp_check.json'

const html = '<b>结果</b>'
const task = {
  id: 1,
  state: 'running',
  plugin: 'p',
  action: 'a',
  input: { x: 1 },
} as Task
let observer: Observer
let cleanup: () => void
async function mount(
  component: Component,
  props: Record<string, unknown>,
  overrides: Partial<Transport> = {},
) {
  const root = document.body.appendChild(document.createElement('div'))
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/:pathMatch(.*)*', component }],
  })
  await router.push('/')
  const app = createApp({ render: () => h(component, props) })
  const pinia = createPinia()
  app
    .use(pinia)
    .use(router)
    .provide(transport, {
      ...http,
      plugins: async () => ({ plugins: [], errors: [] }),
      presets: async () => ({ items: [] }),
      subscribe(o) {
        observer = o
        return vi.fn()
      },
      ...overrides,
    })
  const stop = app.runWithContext(() => useSession(pinia).start())
  app.mount(root)
  cleanup = () => {
    stop()
    app.unmount()
    root.remove()
  }
  await nextTick()
  return root
}
afterEach(() => {
  cleanup?.()
  vi.restoreAllMocks()
  vi.unstubAllGlobals()
  vi.useRealTimers()
})
it.each([
  [
    'table',
    {
      columns: [{ key: 'status', title: html }],
      rows: ['ok', 'failed', 'unstable', 'unverified', null, false, 1].map((status) => ({
        status,
      })),
    },
    { columns: [], rows: [] },
  ],
  ['text', { text: html }, { text: '' }],
  [
    'chart',
    {
      series: [
        {
          name: html,
          points: [
            [1, 2],
            [3, 4],
          ],
        },
      ],
    },
    { series: [] },
  ],
  ['keyvalue', { items: [{ label: html, value: null }] }, { items: [] }],
] as const)('%s 转义内容、空数据和错误结构', async (view, data, empty) => {
  let root = await mount(Result, { view, data })
  expect(root.textContent).toContain(html)
  expect(root.querySelector('b')).toBeNull()
  if (view === 'table')
    for (const word of ['✓', '△', '✕', '?', '—', 'false', '1'])
      expect(root.textContent).toContain(word)
  if (view === 'chart') expect(root.querySelector('polyline')).toBeTruthy()
  cleanup()
  root = await mount(Result, { view, data: empty })
  expect(root.textContent).toContain('暂无数据')
  cleanup()
  root = await mount(Result, {
    view,
    data: {
      rows: [null],
      items: [false],
      series: [{ points: [null] }],
      text: 12,
    },
  })
  expect(root.querySelector('pre')?.textContent).toContain('"rows"')
})
it('对象增删、谨慎确认、422 对应行定位', async () => {
  const create = vi
    .fn()
    .mockRejectedValue(new ApiError(422, 'invalid_input', '输入有误', '/targets/0/port', 'minimum'))
  const root = await mount(
    ActionPage,
    { plugin: 'p', action: { id: 'a', input_schema: tcp, risk: 'caution' } },
    { create },
  )
  const click = (label: string) =>
    Array.from(root.querySelectorAll('button'))
      .find((b) => b.textContent?.includes(label))!
      .click()
  click('添加')
  await nextTick()
  expect(root.querySelectorAll('.row')).toHaveLength(2)
  click('删除')
  await nextTick()
  const inputs = root.querySelectorAll<HTMLInputElement>('.row input')
  for (const [i, value] of ['localhost', '80'].entries()) {
    inputs[i].value = value
    inputs[i].dispatchEvent(new Event('input'))
  }
  const submit = () => root.querySelector('form')!.dispatchEvent(new Event('submit'))
  const dialog = root.querySelector('dialog')!
  dialog.showModal ??= () => {
    dialog.open = true
  }
  dialog.close ??= () => {
    dialog.open = false
  }
  inputs[1].focus()
  submit()
  expect(dialog.open).toBe(true)
  expect(document.activeElement?.textContent).toBe('取消')
  dialog.dispatchEvent(new Event('cancel', { cancelable: true }))
  expect(dialog.open).toBe(false)
  expect(document.activeElement).toBe(inputs[1])
  expect(create).not.toHaveBeenCalled()
  submit()
  click('确认执行')
  await nextTick()
  await nextTick()
  expect(root.querySelector('[data-path="/targets/0/port"]')?.textContent).toContain('minimum')
})
it('先订阅再合并历史，重连与取消冲突均刷新详情，终态以接口为准', async () => {
  vi.useFakeTimers()
  const detail = vi.fn().mockResolvedValue(task)
  const history = vi.fn().mockResolvedValue({
    items: [{ id: 1, payload: { message: '日志' } }],
    next: null,
  })
  const cancel = vi.fn().mockRejectedValue(new ApiError(409, 'task_finished', '已完成'))
  const root = await mount(Detail, { id: 1 }, { task: detail, history, cancel })
  expect(history).not.toHaveBeenCalled()
  observer.status('已连接')
  observer.event({
    id: 1,
    task_id: 1,
    created_at: 1,
    kind: 'state',
    payload: { state: 'failed', message: '日志' },
  })
  await vi.advanceTimersByTimeAsync(110)
  expect(root.querySelectorAll('.logs button')).toHaveLength(1)
  expect(root.textContent).toContain('执行中')
  observer.status('正在重连')
  observer.status('已连接')
  await vi.advanceTimersByTimeAsync(0)
  expect(history).toHaveBeenCalledTimes(2)
  expect(detail).toHaveBeenCalledTimes(4)
  detail.mockResolvedValue({
    ...task,
    state: 'failed',
    error_code: 'exited',
    error_message: '服务退出',
  })
  const button = root.querySelector('button')!
  button.click()
  await nextTick()
  expect(button.disabled).toBe(true)
  await vi.advanceTimersByTimeAsync(0)
  expect(root.textContent).toContain('结果未知')
  expect(root.textContent).toContain('服务退出')
  observer.reset()
  await nextTick()
  expect(root.querySelector('.logs button')).toBeNull()
})
it('重连刷新任务列表', async () => {
  const tasks = vi.fn().mockResolvedValue({ items: [], next: null })
  await mount(Tasks, {}, { tasks })
  observer.status('已连接')
  await nextTick()
  observer.status('正在重连')
  observer.status('已连接')
  await nextTick()
  expect(tasks).toHaveBeenCalledTimes(3)
})
it('窄屏默认仅展示移动动作，可切换全部并搜索', async () => {
  vi.stubGlobal('matchMedia', () => ({ matches: true }))
  const root = await mount(
    Finder,
    {},
    {
      plugins: async () => ({
        plugins: [
          {
            id: 'p',
            name: '插件',
            version: '1',
            actions: [true, false].map((mobile) => ({
              id: String(mobile),
              mobile,
              title: mobile ? '网络检测' : '回显',
              risk: 'safe',
              input_schema: {},
              result_view: 'table',
            })),
          },
        ],
        errors: [{ code: 'load', path: 'path', message: '加载失败' }],
      }),
    },
  )
  await nextTick()
  expect(root.textContent).toContain('网络检测')
  expect(root.textContent).toContain('加载失败')
  expect(root.textContent).not.toContain('回显')
  root.querySelector<HTMLInputElement>('input[type=checkbox]')!.click()
  await nextTick()
  expect(root.textContent).toContain('回显')
  const search = root.querySelector<HTMLInputElement>('input[type=search]')!
  search.value = '回显'
  search.dispatchEvent(new Event('input'))
  await nextTick()
  expect(root.textContent).not.toContain('网络检测')
})
it('虚拟日志只挂载可见行，滚动后可展开长文本', async () => {
  const entries = Array.from({ length: 1000 }, (_, id) => ({
    id,
    created_at: 0,
    payload: { message: '日志' + id + ' / ' + html },
  }))
  const root = await mount(LogView, { entries })
  const logs = root.querySelector<HTMLElement>('.logs')!
  logs.scrollTop = 900 * 22
  logs.dispatchEvent(new Event('scroll'))
  await nextTick()
  expect(logs.childElementCount).toBe(1)
  expect(logs.querySelectorAll('button').length).toBeLessThan(20)
  logs.querySelectorAll('button')[2].click()
  await nextTick()
  expect(root.querySelector('pre')?.textContent).toContain('日志900 / ' + html)
})
it.each([
  {
    name: 'ping',
    keys: 'host ip resolve_ms raw sent success loss_percent min_ms avg_ms p95_ms max_ms jitter_ms status message',
    row: {
      host: 'localhost',
      ip: '127.0.0.1',
      resolve_ms: 1,
      sent: 4,
      success: 4,
      loss_percent: 0,
      min_ms: 1,
      avg_ms: 1,
      p95_ms: 1,
      max_ms: 1,
      jitter_ms: 0,
      status: 'ok',
      message: '',
    },
    missing: 1,
  },
  {
    name: 'traceroute',
    keys: 'hop reached ip ms lost message',
    row: { message: '无法解析路由追踪输出' },
    missing: 5,
  },
])('$name 缺少列时仍渲染表格', async ({ keys, row, missing }) => {
  const columns = keys.split(' ').map((key) => ({ key, title: key }))
  const root = await mount(Result, { view: 'table', data: { columns, rows: [row] } })
  const cells = Array.from(root.querySelectorAll('td'), (td) => td.textContent?.trim())
  expect(cells).toHaveLength(columns.length)
  expect(cells.filter((v) => v === '—')).toHaveLength(missing)
  expect(cells.at(-1)).toBe(row.message)
})
it.each([{ value: [] }, { value: { nested: 1 } }])('非标量单元格退回 JSON', async ({ value }) => {
  const root = await mount(Result, {
    view: 'table',
    data: {
      columns: [{ key: 'x', title: '说明' }],
      rows: [{ x: value }],
    },
  })
  expect(root.querySelector('pre')?.textContent).toContain('"x"')
})
it('必填优先，组内按定义顺序，自动展开错误选项', async () => {
  const input_schema = {
    type: 'object',
    required: ['a', 'z'],
    properties: {
      threshold: { type: 'number', minimum: 0 },
      z: { type: 'integer', default: 1 },
      a: { type: 'string', default: 'x' },
    },
  }
  const root = await mount(ActionPage, {
    plugin: 'p',
    action: { id: 'a', risk: 'safe', input_schema },
  })
  const inputs = root.querySelectorAll<HTMLInputElement>('form.panel input')
  expect(Array.from(inputs, (i) => i.getAttribute('aria-label'))).toEqual(['z', 'a', 'threshold'])
  expect(inputs[0].inputMode).toBe('numeric')
  expect(inputs[2].inputMode).toBe('decimal')
  const advanced = root.querySelector('details')!
  expect(advanced.open).toBe(false)
  inputs[2].value = '-1'
  inputs[2].dispatchEvent(new Event('input'))
  root.querySelector('form')!.dispatchEvent(new Event('submit'))
  await nextTick()
  expect(advanced.open).toBe(true)
  expect(advanced.textContent).toContain('最小值')
  cleanup()
  const optional = await mount(ActionPage, {
    plugin: 'p',
    action: { id: 'a', risk: 'safe', input_schema: { ...input_schema, required: [] } },
  })
  expect(optional.querySelector('details')?.open).toBe(true)
})

it('时长列按秒筛选，显示分秒或时分秒，保留原始顺序', async () => {
  const root = await mount(Result, {
    view: 'table',
    live: { search: '时长>=60', hierarchy: false },
    data: {
      columns: [{ key: 'elapsed', title: '时长', format: 'duration' }],
      rows: [3723, 59, 1122, 60].map((elapsed) => ({ elapsed })),
    },
  })
  expect(Array.from(root.querySelectorAll('td'), (td) => td.textContent?.trim())).toEqual([
    '1:02:03',
    '18:42',
    '01:00',
  ])
})
it('连接列表加载完成前不能执行', async () => {
  const saved = { id: 7, plugin: 'p', name: '库', version: 1, environment: 'test', config: {} }
  let deliver: (v: { items: never[] }) => void = () => {}
  const root = await mount(
    ActionPage,
    {
      plugin: 'p',
      connection: 7,
      action: { id: 'a', title: '恢复验证', risk: 'caution', connection: true, input_schema: {} },
    },
    { connections: () => new Promise((resolve) => (deliver = resolve)) },
  )
  const button = root.querySelector<HTMLButtonElement>('button.primary')!
  const dialog = [...root.querySelectorAll('dialog')].find((d) =>
    d.textContent.includes('确认执行'),
  )!
  dialog.showModal = () => dialog.setAttribute('open', '')
  expect(button.disabled).toBe(true)
  root.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }))
  await nextTick()
  expect(root.textContent).not.toContain('请选择连接')
  deliver({ items: [saved] as never[] })
  await vi.waitFor(() => expect(button.disabled).toBe(false))
  button.click()
  await nextTick()
  expect(dialog.hasAttribute('open')).toBe(true)
})
