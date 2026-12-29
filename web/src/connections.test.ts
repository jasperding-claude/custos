// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { createApp, nextTick } from 'vue'
import { createMemoryHistory, createRouter } from 'vue-router'
import { createPinia } from 'pinia'
import {
  ApiError,
  type Catalog,
  type Draft,
  type Entry,
  type Observer,
  type Saved,
  type Task,
  type Transport,
} from './api'
import App from './App.vue'
import Audit from './Audit.vue'
import ConnectionForm from './ConnectionForm.vue'
import ConnectionPage from './ConnectionPage.vue'
import Connections from './Connections.vue'
import Detail from './Detail.vue'
import Home from './Home.vue'
import { split } from './connections'
import { supported } from './schema'
import { http } from './http'
import { transport } from './session'
import mysql from '../../plugins/mysql/schemas/connection.json'

const none = { type: 'object', properties: {}, additionalProperties: false }
const kill = {
  type: 'object',
  properties: { n: { type: 'integer', title: '编号' } },
  required: ['n'],
}
const base = { mobile: true, result_view: 'text', connection: true }
const catalog: Catalog = {
  errors: [],
  plugins: [
    {
      id: 'db',
      name: '数据库',
      version: '1.0.0',
      connection: { schema: mysql, test: 'check' },
      actions: [
        { ...base, id: 'check', title: '检查', risk: 'safe', input_schema: none },
        { ...base, id: 'view', title: '概况', risk: 'safe', input_schema: none },
        { ...base, id: 'kill_preview', title: '预览终止', risk: 'safe', input_schema: kill },
        { ...base, id: 'kill', title: '终止', risk: 'dangerous', preview: 'kill_preview', input_schema: kill },
      ],
    },
  ],
}
const SECRET = 'top-secret-value'
let saved: Saved[],
  tasks: Task[],
  api: Transport,
  observer: Observer,
  root: HTMLElement,
  router: ReturnType<typeof createRouter>,
  stop: () => void
let seen: Draft[]

function record(c: Partial<Saved>): Saved {
  return {
    id: 1, name: '生产库', plugin: 'db', version: 1,
    config: { host: 'h1', port: 3306, user: 'ops', tls: 'preferred' },
    secrets: ['password'], last_test: null, ...c,
  }
}
/** 任务立即结束，结果为文本。 */
function done(plugin: string, action: string, input: unknown, extra: Partial<Task> = {}) {
  const t = {
    id: tasks.length + 1, plugin, action, input, plugin_version: '1', state: 'succeeded',
    created_at: 1, started_at: 1, ended_at: 2, error_code: null, error_message: null,
    result: { text: action + ' 的结果' }, ...extra,
  } as Task
  tasks.push(t)
  return t
}
beforeEach(() => {
  saved = [record({})]
  tasks = []
  seen = []
  api = {
    ...http,
    plugins: vi.fn(async () => catalog),
    presets: async () => ({ items: [] }),
    history: async () => ({ items: [], next: null }),
    subscribe(o) {
      observer = o
      return () => {}
    },
    tasks: vi.fn(async () => ({ items: [], next: null })),
    task: vi.fn(async (id: number) => tasks[id - 1]),
    connections: vi.fn(async () => ({ items: saved })),
    connection: vi.fn(async (id: number) => {
      const c = saved.find((c) => c.id === id)
      if (!c) throw new ApiError(404, 'connection_not_found', '找不到连接')
      return c
    }),
    create: vi.fn(async (plugin, action, input) => done(plugin, action, input)),
    createConnection: vi.fn(async (d: Draft) => {
      seen.push({ ...d, secrets: { ...d.secrets } })
      if (saved.some((c) => c.name === d.name))
        throw new ApiError(409, 'connection_exists', '已有同名连接')
      const c = record({ id: 2, name: d.name, secrets: Object.keys(d.secrets) })
      saved.push(c)
      return c
    }),
    updateConnection: vi.fn(async (id: number, version: number, d: Draft) => {
      seen.push({ ...d, secrets: { ...d.secrets } })
      const c = saved.find((c) => c.id === id)!
      if (c.version !== version)
        throw new ApiError(409, 'connection_conflict', '连接已被修改，请刷新后重试')
      return Object.assign(c, { name: d.name, version: version + 1 })
    }),
    deleteConnection: vi.fn(async (id: number) => {
      saved = saved.filter((c) => c.id !== id)
    }),
    testConnection: vi.fn(async () => done('db', 'check', {})),
    testDraft: vi.fn(async (d: Draft) => {
      seen.push({ ...d, secrets: { ...d.secrets } })
      return done('db', 'check', {})
    }),
    audit: vi.fn(async () => ({ items: [], next: null })),
  }
})
afterEach(() => {
  stop?.()
  vi.restoreAllMocks()
})
async function settle() {
  for (let i = 0; i < 12; i++) await new Promise((r) => setTimeout(r))
}
async function open(path: string) {
  root = document.body.appendChild(document.createElement('div'))
  const id = (r: { params: Record<string, unknown> }) => ({ id: Number(r.params.id) })
  router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: Home },
      { path: '/action/:plugin/:action', component: Home },
      { path: '/connections', component: Connections },
      { path: '/connections/new', component: ConnectionForm },
      { path: '/connections/:id', component: ConnectionPage, props: id },
      { path: '/connections/:id/edit', component: ConnectionForm, props: id },
      { path: '/audit', component: Audit },
      { path: '/tasks/:id', component: Detail, props: id },
    ],
  })
  await router.push(path)
  const app = createApp(App)
  app.use(createPinia()).use(router).provide(transport, api).mount(root)
  stop = () => {
    app.unmount()
    root.remove()
  }
  await settle()
}
const field = (label: string) =>
  root.querySelector<HTMLInputElement>('[aria-label="' + label + '"]')!
async function type(label: string, value: string) {
  const el = field(label)
  el.value = value
  el.dispatchEvent(new Event(el.tagName === 'SELECT' ? 'change' : 'input'))
  await nextTick()
}
const button = (text: string) =>
  Array.from(root.querySelectorAll('button')).find((b) => b.textContent?.trim() === text)
async function click(text: string) {
  const el = button(text)
  if (!el) throw new Error('没有按钮 ' + text)
  el.click()
  await settle()
}

it('敏感字段从表单中拆出，其余字段均可生成', () => {
  const { plain, secrets } = split(mysql)
  expect(secrets.map((s) => s.key)).toEqual(['password'])
  expect(Object.keys(plain.properties!)).not.toContain('password')
  expect(supported(plain)).toBe(true)
})

it('新增：先测试再保存，密码只提交给接口，保存后清除', async () => {
  const logs = (['log', 'warn', 'error', 'info'] as const).map((k) => vi.spyOn(console, k))
  await open('/connections/new')
  await click('保存')
  expect(root.textContent).toContain('请检查标记的字段')
  expect(api.createConnection).not.toHaveBeenCalled()
  await type('主机', 'h2')
  await type('用户名', 'ops')
  await type('密码', SECRET)
  expect(field('密码').type).toBe('password')
  expect(field('密码').autocomplete).toBe('new-password')
  // 测试不要求名称，结果显示在本页，已填写的密码仍可用于保存。
  await click('测试连接')
  expect(root.textContent).toContain('check 的结果')
  expect(seen[0].secrets).toEqual({ password: SECRET })
  await type('名称', '生产库')
  await click('保存')
  expect(root.textContent).toContain('已有同名连接')
  await type('名称', '测试库')
  await click('保存')
  expect(seen.at(-1)).toMatchObject({ name: '测试库', plugin: 'db', secrets: { password: SECRET } })
  expect(String((seen.at(-1)!.config as Record<string, unknown>).port)).toBe('3306')
  expect(router.currentRoute.value.path).toBe('/connections/2')
  // 路由、页面、浏览器存储和控制台中都没有密码。
  expect(router.currentRoute.value.fullPath + root.innerHTML).not.toContain(SECRET)
  for (const el of root.querySelectorAll('input')) expect(el.value).not.toContain(SECRET)
  expect(localStorage.length + sessionStorage.length).toBe(0)
  for (const log of logs) expect(JSON.stringify(log.mock.calls)).not.toContain(SECRET)
})

it('编辑：留空不修改密码，可清除，版本冲突后载入最新内容', async () => {
  await open('/connections/1/edit')
  expect(field('主机').value).toBe('h1')
  expect(field('密码').value).toBe('')
  expect(field('密码').placeholder).toContain('已设置')
  await click('测试连接')
  expect(api.testDraft).toHaveBeenCalledWith(expect.anything(), 1)
  expect(seen[0].secrets).toEqual({})
  saved[0] = { ...saved[0], version: 5, config: { host: 'h9', user: 'ops' } }
  await click('保存')
  expect(root.textContent).toContain('连接已被修改')
  await click('载入最新内容')
  expect(field('主机').value).toBe('h9')
  root.querySelector<HTMLInputElement>('.check input')!.click()
  await nextTick()
  await click('保存')
  expect(api.updateConnection).toHaveBeenLastCalledWith(1, 5, expect.anything())
  expect(seen.at(-1)!.secrets).toEqual({ password: null })
})

it('删除需再次确认，被引用时说明原因', async () => {
  vi.mocked(api.deleteConnection).mockRejectedValueOnce(
    new ApiError(409, 'connection_referenced', '仍被引用', undefined, undefined, {
      tasks: [7], presets: [1, 2],
    }),
  )
  await open('/connections/1')
  await click('删除')
  expect(api.deleteConnection).not.toHaveBeenCalled()
  await click('确认删除')
  expect(root.textContent).toContain('#7')
  expect(root.textContent).toContain('2 个已存配置')
  await click('删除')
  await click('确认删除')
  expect(router.currentRoute.value.path).toBe('/connections')
  expect(root.textContent).toContain('还没有连接')
})

it('详情列出动作并带入连接，不单独显示预览动作', async () => {
  saved.push(record({ id: 2, name: '测试库' }))
  await open('/connections/2')
  expect(api.tasks).toHaveBeenCalledWith(undefined, 2)
  const cards = Array.from(root.querySelectorAll<HTMLAnchorElement>('.card'))
  expect(cards.map((c) => c.querySelector('strong')!.textContent)).toEqual(['概况', '终止'])
  cards[0].click()
  await settle()
  expect(root.querySelector('select')!.selectedOptions[0].textContent).toContain('测试库')
  await click('执行动作')
  expect(api.create).toHaveBeenCalledWith('db', 'view', {}, 2, undefined)
})

it('未选择连接不能执行，已删除的连接须重新选择', async () => {
  saved = [record({ id: 1 }), record({ id: 2, name: '测试库' })]
  await open('/action/db/view')
  await click('执行动作')
  expect(root.textContent).toContain('请选择连接')
  expect(api.create).not.toHaveBeenCalled()
  await router.push('/action/db/view?connection=9')
  await settle()
  expect(root.textContent).toContain('原来的连接已删除')
})

it('危险操作：预览、名称完全一致后执行，参数固定为预览时的内容', async () => {
  await open('/action/db/kill?connection=1')
  await type('编号', '5')
  await click('预览影响')
  expect(vi.mocked(api.create).mock.calls[0].slice(0, 2)).toEqual(['db', 'kill_preview'])
  expect(root.textContent).toContain('kill_preview 的结果')
  expect(field('确认名称').value).toBe('')
  for (const [name, ok] of [['', false], ['生产', false], ['生产库 ', false], ['生产库', true]] as const) {
    await type('确认名称', name)
    expect(button('终止')!.disabled).toBe(!ok)
  }
  // 修改参数后预览作废。
  await type('编号', '6')
  expect(field('确认名称')).toBeNull()
  await click('预览影响')
  await type('确认名称', '生产库')
  await click('终止')
  const call = vi.mocked(api.create).mock.calls.at(-1)!
  expect(call.slice(0, 2)).toEqual(['db', 'kill'])
  expect(String((call[2] as Record<string, unknown>).n)).toBe('6')
  expect(call.slice(3)).toEqual([1, { name: '生产库', preview_task: 2 }])
  expect(router.currentRoute.value.path).toBe('/tasks/3')
})

it('更换连接、预览失败或确认被拒绝时须重新预览', async () => {
  saved.push(record({ id: 2, name: '测试库' }))
  await open('/action/db/kill?connection=1')
  await type('编号', '5')
  await click('预览影响')
  const select = field('连接') as unknown as HTMLSelectElement
  select.selectedIndex = 2
  select.dispatchEvent(new Event('change'))
  await settle()
  expect(field('确认名称')).toBeNull()
  vi.mocked(api.create).mockImplementationOnce(async (p, a, i) =>
    done(p, a, i, { state: 'failed', error_message: '会话不存在', result: null }),
  )
  await click('预览影响')
  expect(root.textContent).toContain('会话不存在')
  expect(field('确认名称')).toBeNull()
  await click('预览影响')
  expect(root.textContent).toContain('请输入「测试库」')
  await type('确认名称', '测试库')
  vi.mocked(api.create).mockRejectedValueOnce(
    new ApiError(428, 'confirmation_required', '需要确认', undefined, undefined, {
      detail: 'preview_expired',
    }),
  )
  await click('终止')
  expect(root.textContent).toContain('超过 10 分钟')
  expect(field('确认名称')).toBeNull()
})

it('等待预览期间修改参数，迟到的结果不会显示', async () => {
  await open('/action/db/kill?connection=1')
  await type('编号', '5')
  let finish!: (t: Task) => void
  vi.mocked(api.task).mockReturnValueOnce(new Promise((r) => (finish = r)))
  await click('预览影响')
  await type('编号', '6')
  finish(tasks[0])
  await settle()
  expect(field('确认名称')).toBeNull()
})

it('从结果行进入后续动作，带入参数和连接，忽略未知动作', async () => {
  saved.push(record({ id: 2, name: '测试库' }))
  const row = (n: number, id: string) => ({ n, actions: [{ id, input: { n } }] })
  tasks.push({
    ...done('db', 'view', {}), id: 2, connection_id: 2,
    result: { columns: [{ key: 'n', title: '编号' }], rows: [row(5, 'missing'), row(7, 'kill')] },
  })
  vi.mocked(api.plugins).mockResolvedValue({
    ...catalog,
    plugins: catalog.plugins.map((p) => ({
      ...p, actions: p.actions.map((a) => (a.id === 'view' ? { ...a, result_view: 'table' } : a)),
    })),
  })
  await open('/tasks/2')
  expect(Array.from(root.querySelectorAll('tbody tr')).map((r) => r.children.length)).toEqual([2, 2])
  expect(root.querySelectorAll('tbody button')).toHaveLength(1)
  await click('终止')
  expect(router.currentRoute.value.path).toBe('/action/db/kill')
  expect(field('编号').value).toBe('7')
  expect(root.querySelector('select')!.selectedOptions[0].textContent).toContain('测试库')
})

it('事件到达后立即取得结果，不等待下次轮询', async () => {
  await open('/connections/1')
  vi.mocked(api.task).mockImplementationOnce(async (id) => ({ ...tasks[id - 1], ended_at: null }))
  await click('测试连接')
  expect(root.textContent).not.toContain('check 的结果')
  observer.event({ id: 1, task_id: 1, kind: 'state', created_at: 1, payload: {} } as Entry)
  await settle()
  expect(root.textContent).toContain('check 的结果')
})

it('审计按条件筛选并翻页', async () => {
  const entry = {
    id: 9, created_at: 1, source: 'local', event: 'task.finished', plugin: 'db', action: 'kill',
    connection_id: 1, connection_name: '生产库', task_id: 3, risk: 'dangerous', result: 'failed',
    detail: 'error -32006',
  }
  vi.mocked(api.audit).mockResolvedValue({ items: [entry], next: 9 })
  await open('/audit')
  const row = root.querySelector('tbody tr')!.textContent!
  for (const text of ['任务结束', '终止', '生产库', '失败', '错误码 -32006', '#3'])
    expect(row).toContain(text)
  await click('更早记录')
  expect(api.audit).toHaveBeenLastCalledWith(expect.objectContaining({ before: 9 }))
  await type('事件', 'connection.deleted')
  await settle()
  expect(api.audit).toHaveBeenLastCalledWith(
    expect.objectContaining({ before: undefined, event: 'connection.deleted' }),
  )
})
