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
import Tasks from './Tasks.vue'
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
        {
          ...base,
          id: 'kill',
          title: '终止',
          risk: 'dangerous',
          preview: 'kill_preview',
          input_schema: kill,
        },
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
    environment: 'production',
    id: 1,
    name: '生产库',
    plugin: 'db',
    version: 1,
    config: { host: 'h1', port: 3306, user: 'ops', tls: 'preferred' },
    secrets: ['password'],
    last_test: null,
    ...c,
  }
}
function done(plugin: string, action: string, input: unknown, extra: Partial<Task> = {}) {
  const t = {
    id: tasks.length + 1,
    plugin,
    action,
    input,
    plugin_version: '1',
    state: 'succeeded',
    created_at: 1,
    started_at: 1,
    ended_at: 2,
    error_code: null,
    error_message: null,
    result: { text: action + ' 的结果' },
    ...extra,
  } as Task
  tasks.push(t)
  return t
}
beforeEach(() => {
  localStorage.clear()
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true
  }
  HTMLDialogElement.prototype.close = function () {
    this.open = false
  }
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
      const updated = { ...c, name: d.name, environment: d.environment, version: version + 1 }
      saved[saved.indexOf(c)] = updated
      return updated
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
  await new Promise<void>((resolve) => setImmediate(resolve))
}
async function open(path: string) {
  root = document.body.appendChild(document.createElement('div'))
  const id = (r: { params: Record<string, unknown> }) => ({ id: Number(r.params.id) })
  router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: Home },
      { path: '/action/:plugin/:action', component: Home },
      { path: '/views/:plugin/:view/:id', component: Home },
      { path: '/connections', component: Connections },
      { path: '/connections/new', component: ConnectionForm },
      { path: '/connections/:id', component: ConnectionPage, props: id },
      { path: '/connections/:id/edit', component: ConnectionForm, props: id },
      { path: '/audit', component: Audit },
      { path: '/tasks', component: Tasks },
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
  Array.from(root.querySelectorAll<HTMLButtonElement>('main button,dialog[open] button')).find(
    (b) => b.textContent?.trim() === text,
  )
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
  expect(router.currentRoute.value.fullPath + root.innerHTML).not.toContain(SECRET)
  for (const el of root.querySelectorAll('input')) expect(el.value).not.toContain(SECRET)
  expect(sessionStorage.length).toBe(0)
  expect(Object.keys(localStorage).sort()).toEqual(['custos.current', 'custos.tabs'])
  expect(localStorage.getItem('custos.current')).toBe('/connections/2')
  expect(JSON.parse(localStorage.getItem('custos.tabs')!)).toEqual([
    { path: '/' },
    { path: '/connections/2' },
  ])
  expect(JSON.stringify(localStorage)).not.toContain(SECRET)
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
      tasks: [7],
      presets: [1, 2],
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
  const cards = Array.from(root.querySelectorAll<HTMLAnchorElement>('.action-link'))
  expect(cards.map((c) => c.querySelector('strong')!.textContent)).toEqual(['概况', '终止'])
  cards[0].click()
  await settle()
  expect(
    root.querySelector<HTMLSelectElement>('main select')!.selectedOptions[0].textContent,
  ).toContain('测试库')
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
  for (const [name, ok] of [
    ['', false],
    ['生产', false],
    ['生产库 ', false],
    ['生产库', true],
  ] as const) {
    await type('确认名称', name)
    expect(button('终止')!.disabled).toBe(!ok)
  }
  await type('编号', '6')
  expect(field('确认名称')).toBeNull()
  await click('预览影响')
  await type('确认名称', '生产库')
  await click('终止')
  const call = vi.mocked(api.create).mock.calls.at(-1)!
  expect(call.slice(0, 2)).toEqual(['db', 'kill'])
  expect(String((call[2] as Record<string, unknown>).n)).toBe('6')
  expect(call.slice(3)).toEqual([1, { name: '生产库', preview_task: 2 }])
  expect(router.currentRoute.value.path).toBe('/action/db/kill')
  expect(root.querySelector('[data-task]')?.getAttribute('data-task')).toBe('3')
  expect(root.textContent).toContain('kill 的结果')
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
    ...done('db', 'view', {}),
    id: 2,
    connection_id: 2,
    result: { columns: [{ key: 'n', title: '编号' }], rows: [row(5, 'missing'), row(7, 'kill')] },
  })
  vi.mocked(api.plugins).mockResolvedValue({
    ...catalog,
    plugins: catalog.plugins.map((p) => ({
      ...p,
      actions: p.actions.map((a) => (a.id === 'view' ? { ...a, result_view: 'table' } : a)),
    })),
  })
  await open('/tasks/2')
  expect(Array.from(root.querySelectorAll('tbody tr')).map((r) => r.children.length)).toEqual([
    2, 2,
  ])
  expect(root.querySelectorAll('tbody button')).toHaveLength(1)
  await click('终止')
  expect(router.currentRoute.value.path).toBe('/action/db/kill')
  expect(field('编号').value).toBe('7')
  expect(
    root.querySelector<HTMLSelectElement>('main select')!.selectedOptions[0].textContent,
  ).toContain('测试库')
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
    id: 9,
    created_at: 1,
    source: 'local',
    event: 'task.finished',
    plugin: 'db',
    action: 'kill',
    connection_id: 1,
    connection_name: '生产库',
    task_id: 3,
    risk: 'dangerous',
    result: 'failed',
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

function key(target: EventTarget, key: string, options: KeyboardEventInit = {}) {
  const e = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, key, ...options })
  target.dispatchEvent(e)
  return e.defaultPrevented
}
it('按标签所属连接切换生产提示，改名与环境变更同步更新', async () => {
  saved.push(record({ id: 2, name: '测试', environment: 'test' }))
  await open('/action/db/view?connection=1')
  const bar = () => root.querySelector('.production')?.textContent
  expect(bar()).toContain('ops@h1:3306')
  await type('连接', '2')
  expect(bar()).toBeUndefined()
  await router.push('/connections/1')
  await settle()
  expect(bar()).toContain('生产环境')
  await router.push('/connections/1/edit')
  await settle()
  await type('环境', 'test')
  await type('名称', '已更名')
  await click('保存')
  expect(bar()).toBeUndefined()
  expect(root.querySelector('[role=tab][aria-selected=true]')?.textContent).toContain('已更名')
  expect(root.querySelector('nav')?.textContent).toContain('已更名')
})

it('恢复标签和审计筛选，动作输入和额外查询参数不写入存储，删除后可关闭', async () => {
  await open('/audit')
  await type('事件', 'connection.deleted')
  await router.push('/action/db/kill?connection=1&extra=private-query')
  await settle()
  await type('编号', '90887766')
  await router.push('/connections/1')
  await settle()
  expect(JSON.stringify(localStorage)).not.toMatch(/90887766|private-query/)
  stop()
  saved = []
  await open('/audit')
  expect(field('事件').value).toBe('connection.deleted')
  const tabs = () => Array.from(root.querySelectorAll<HTMLButtonElement>('[role=tab]'))
  expect(tabs()).toHaveLength(3)
  tabs()[2].focus()
  key(tabs()[2], 'ArrowRight')
  await settle()
  expect(document.activeElement).toBe(tabs()[0])
  tabs()[2].click()
  await settle()
  expect(root.querySelector('main')?.textContent).toContain('找不到连接')
  key(tabs()[2], 'Delete')
  await settle()
  expect(tabs()).toHaveLength(2)
  expect(router.currentRoute.value.path).toBe('/action/db/kill')
  expect(root.textContent).toContain('原来的连接已删除')
})

it('查找框焦点、输入法与浏览器保留快捷键，选择动作只跳转', async () => {
  await open('/audit')
  const ctrl = { ctrlKey: true }
  for (const k of ['w', '1', 'r']) expect(key(window, k, ctrl)).toBe(false)
  expect(key(window, 'k', { ...ctrl, isComposing: true })).toBe(false)
  expect(key(field('动作标识'), 'k', ctrl)).toBe(true)
  root.querySelector<HTMLButtonElement>('.finder button')!.click()
  expect(key(window, 'k', ctrl)).toBe(true)
  const search = field('搜索')
  expect(document.activeElement).toBe(search)
  await type('搜索', '概况')
  expect(root.querySelectorAll('[role=option]')).toHaveLength(1)
  key(search, 'Enter', { isComposing: true })
  await settle()
  expect(router.currentRoute.value.path).toBe('/audit')
  key(search, 'Enter')
  await settle()
  expect(router.currentRoute.value.path).toBe('/action/db/view')
  expect(api.create).not.toHaveBeenCalled()
})

it('树可用方向键展开，弹窗 Esc 清除密码和危险确认', async () => {
  await open('/')
  const home = root.querySelector<HTMLElement>('[role=treeitem]')!
  key(home, 'ArrowDown')
  await nextTick()
  key(document.activeElement!, 'ArrowDown')
  await nextTick()
  const connection = document.activeElement!
  expect(connection.textContent).toContain('生产库')
  key(connection, 'ArrowRight')
  await nextTick()
  expect(connection.getAttribute('aria-expanded')).toBe('true')
  expect(root.querySelector('nav')?.textContent).not.toContain('预览终止')
  await router.push('/connections/new')
  await settle()
  await type('密码', SECRET)
  const cancel = async () => {
    root.querySelector('dialog[open]')!.dispatchEvent(new Event('cancel', { cancelable: true }))
    await settle()
  }
  await cancel()
  expect(field('密码')).toBeNull()
  expect(JSON.stringify(localStorage)).not.toContain(SECRET)
  await router.push('/action/db/kill?connection=1')
  await settle()
  await type('编号', '42')
  await click('预览影响')
  expect(document.activeElement).toBe(field('确认名称'))
  await cancel()
  expect(field('确认名称')).toBeNull()
  expect(api.create).toHaveBeenCalledTimes(1)
})

it('恢复行选择和滚动位置，行菜单保留编辑入口，回车打开详情', async () => {
  saved.push(record({ id: 2, name: '另一个库' }))
  await open('/connections')
  const rows = () => root.querySelectorAll<HTMLTableRowElement>('tbody tr')
  rows()[0].click()
  key(rows()[0], 'ArrowDown')
  expect(document.activeElement).toBe(rows()[1])
  const main = root.querySelector('main')!
  main.scrollTop = 73
  main.dispatchEvent(new Event('scroll'))
  stop()
  await open('/connections')
  expect(root.querySelector('main')!.scrollTop).toBe(73)
  expect(rows()[1].getAttribute('aria-selected')).toBe('true')
  key(rows()[1], 'ContextMenu')
  await settle()
  expect(root.querySelector('dialog[open]')?.textContent).toContain('编辑')
  await click('关闭')
  key(rows()[1], 'Enter')
  await settle()
  expect(router.currentRoute.value.path).toBe('/connections/2')
})

it('已删除配置的标签不会执行默认输入，可关闭并回到总览', async () => {
  await open('/')
  await router.push('/action/db/view?preset=3')
  await settle()
  expect(root.querySelector('main')?.textContent).toContain('已存配置不存在或已删除')
  root.querySelector('main form')?.dispatchEvent(new Event('submit', { cancelable: true }))
  expect(api.create).not.toHaveBeenCalled()
  key(root.querySelector('[role=tab][aria-selected=true]')!, 'Delete')
  await settle()
  expect(router.currentRoute.value.path).toBe('/')
})

it('输出面板随当前任务切换，支持暂停、调整高度与收起', async () => {
  done('db', 'check', {})
  await open('/tasks/1')
  const output = () => root.querySelector('#output .output')
  const pause = output()!.querySelector<HTMLButtonElement>('[aria-pressed]')!
  pause.click()
  await nextTick()
  expect(pause.getAttribute('aria-pressed')).toBe('true')
  const handle = output()!.querySelector('[role=separator]')!
  key(handle, 'ArrowUp')
  await nextTick()
  expect(handle.getAttribute('aria-valuenow')).toBe('154')
  output()!.querySelector<HTMLButtonElement>('[aria-expanded]')!.click()
  await nextTick()
  expect(output()!.querySelector('.logs')).toBeNull()
  await router.push('/')
  await settle()
  expect(output()).toBeNull()
})

it('主题设置保存在本机，恢复后仍可选择跟随系统', async () => {
  await open('/')
  await type('主题', 'light')
  expect(document.documentElement.dataset.theme).toBe('light')
  stop()
  await open('/')
  expect(field('主题').value).toBe('light')
  await type('主题', 'system')
  expect(localStorage.getItem('custos.theme')).toBe('system')
  await type('主题', 'dark')
  expect(document.documentElement.dataset.theme).toBe('dark')
})

it('树打开安全动作只执行一次，切换与重启均恢复结果，详情复用一个标签', async () => {
  await open('/connections/1')
  root.querySelector<HTMLButtonElement>('nav [title="概况"]')!.click()
  await settle()
  const path = router.currentRoute.value.fullPath
  expect(path).toBe('/action/db/view?connection=1')
  expect(api.create).toHaveBeenCalledTimes(1)
  expect(root.querySelector('.run-summary')).toBeTruthy()
  expect(root.textContent).toContain('view 的结果')
  await router.push('/')
  await settle()
  expect(root.querySelector('#output .output')).toBeNull()
  await router.push(path)
  await settle()
  expect(root.textContent).toContain('view 的结果')
  expect(root.querySelectorAll('#output .output')).toHaveLength(1)
  stop()
  await open(path)
  expect(api.create).toHaveBeenCalledTimes(1)
  expect(root.textContent).toContain('view 的结果')
  await click('重新执行')
  expect(api.create).toHaveBeenCalledTimes(2)
  expect(router.currentRoute.value.fullPath).toBe(path)
  for (const id of [1, 2]) {
    await router.push('/tasks/' + id)
    await settle()
    expect(root.querySelector('[data-task]')?.getAttribute('data-task')).toBe(String(id))
  }
  expect(
    Array.from(root.querySelectorAll('[role=tab]')).filter(
      (el) => el.textContent?.trim() === '任务详情',
    ),
  ).toHaveLength(1)
})

it('动作草稿与预览跟随标签，后台改连接后预览失效，关闭释放内容', async () => {
  const path = '/action/db/kill?connection=1'
  await open(path)
  await type('编号', '765432')
  await click('预览影响')
  await router.push('/')
  await settle()
  expect(root.querySelector('dialog[open]')).toBeNull()
  expect(root.querySelector('.output')).toBeNull()
  await router.push(path)
  await settle()
  expect(field('编号').value).toBe('765432')
  expect(field('确认名称')).toBeTruthy()
  await router.push('/')
  await settle()
  await router.push('/connections/1/edit')
  await settle()
  await type('名称', '已更改')
  await click('保存')
  await router.push(path)
  await settle()
  expect(field('确认名称')).toBeNull()
  expect(field('编号').value).toBe('765432')
  expect(JSON.stringify(localStorage)).not.toContain('765432')
  key(root.querySelector('[role=tab][aria-selected=true]')!, 'Delete')
  await settle()
  await router.push(path)
  await settle()
  expect(field('编号').value).toBe('')
})

it('桌面输入中刷新保留草稿，组合输入不触发，弹窗拦截关闭窗口', async () => {
  vi.stubGlobal('__TAURI_INTERNALS__', {})
  try {
    await open('/')
    await router.push('/action/db/kill?connection=1')
    await settle()
    await type('编号', '746')
    const ctrl = { ctrlKey: true }
    const input = field('编号')
    input.focus()
    expect(key(input, 'r', ctrl)).toBe(true)
    await settle()
    expect(field('编号').value).toBe('746')
    expect(document.activeElement).toBe(input)
    expect(key(input, 'w', { ...ctrl, isComposing: true })).toBe(false)
    expect(key(input, 'k', ctrl)).toBe(true)
    expect(key(field('搜索'), 'w', ctrl)).toBe(true)
    expect(key(field('搜索'), 'r', ctrl)).toBe(true)
    root.querySelector<HTMLButtonElement>('.finder button')!.click()
    expect(key(input, 'w', ctrl)).toBe(true)
    await settle()
    expect(router.currentRoute.value.path).toBe('/')
  } finally {
    vi.unstubAllGlobals()
  }
})

it('恢复时任务已删除回到表单，执行失败后显示原因并允许改参数', async () => {
  const path = '/action/db/view?connection=1'
  localStorage.setItem('custos.tabs', JSON.stringify([{ path, output: 77 }]))
  vi.mocked(api.task).mockRejectedValueOnce(new ApiError(404, 'task_not_found', '任务不存在'))
  await open(path)
  expect(api.create).not.toHaveBeenCalled()
  expect(button('执行动作')).toBeTruthy()
  vi.mocked(api.create).mockImplementationOnce(async () =>
    done('db', 'view', {}, { state: 'failed', error_message: '连接不可用' }),
  )
  await click('执行动作')
  expect(root.querySelector('main')?.textContent).toContain('连接不可用')
  expect(field('连接').value).toBe('1')
  expect(button('执行动作')!.disabled).toBe(false)
})

it('后台动作不轮询，回到前台后读取历史并补齐任务状态', async () => {
  await open('/action/db/view?connection=1')
  observer.status('已连接')
  await settle()
  await click('执行动作')
  const history = vi.fn(async () => ({
    items: [
      { id: 1, task_id: 1, created_at: 1, kind: 'log', payload: { message: '后台新增日志' } },
    ],
    next: null,
  }))
  api.history = history
  await router.push('/audit')
  await settle()
  vi.mocked(api.task).mockClear()
  observer.status('已连接')
  await settle()
  expect(api.task).not.toHaveBeenCalled()
  expect(history).not.toHaveBeenCalled()
  await router.push('/action/db/view?connection=1')
  await settle()
  expect(api.task).toHaveBeenCalledWith(1)
  expect(root.querySelector('.logs')?.textContent).toContain('后台新增日志')
})

it('声明视图按稳定编号保留选择、筛选与菜单，隐藏停止，恢复刷新，失败退避', async () => {
  api.plugins = async () => ({
    errors: [],
    plugins: catalog.plugins.map((p) => ({
      ...p,
      views: [{ id: 'live', action: 'view', title: '实时列表', refresh: 5 }],
      actions: p.actions.map((a) => (a.id === 'view' ? { ...a, result_view: 'table' } : a)),
    })),
  })
  let count = 0,
    fail = false
  const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(false)
  api.view = vi.fn(async () => {
    count++
    if (fail) throw new Error('暂不可用')
    const rows = [
      {
        id: 1,
        n: '目标 ' + count,
        level: 1,
        tones: { n: 'warn' },
        actions: [{ id: 'kill', input: { n: 1 } }],
      },
      { id: 2, n: '另一目标' },
    ]
    return {
      events: [{ kind: 'log', created_at: 1, payload: { message: '日志' } }],
      truncated: false,
      output: {
        metrics: [{ title: '数量', value: 2 }],
        columns: [
          { key: 'id', title: '编号' },
          { key: 'n', title: '值' },
        ],
        rows: count % 2 ? rows : rows.reverse(),
      },
    }
  })
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  try {
    await open('/connections/1')
    expect(root.querySelector('nav [title="更多操作"]')).toBeTruthy()
    root.querySelector<HTMLButtonElement>('nav [title="实时列表"]')!.click()
    await settle()
    expect(count).toBe(1)
    expect(root.querySelector('.metrics')?.textContent).toContain('数量')
    await type('筛选', 'id > 1')
    expect(root.querySelectorAll('.live-grid tbody tr')).toHaveLength(1)
    await type('筛选', '目标')
    const box = root.querySelector<HTMLElement>('.live-grid')!
    box.scrollTop = 25
    box
      .querySelector('tr[data-tone],tbody tr')!
      .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true }))
    await vi.advanceTimersByTimeAsync(5000)
    expect(root.querySelector('tbody tr[aria-selected=true]')?.textContent).toContain('目标 2')
    expect(root.querySelector('[role=menu]')?.textContent).toContain('终止')
    expect(box.scrollTop).toBe(25)
    expect(field('筛选').value).toBe('目标')
    expect(root.querySelector('#output')?.textContent).toContain('日志')
    fail = true
    await vi.advanceTimersByTimeAsync(5000)
    expect(root.textContent).toContain('暂不可用')
    expect(root.textContent).toContain('上次成功')
    expect(box.textContent).toContain('目标 2')
    await vi.advanceTimersByTimeAsync(9999)
    expect(count).toBe(3)
    await vi.advanceTimersByTimeAsync(1)
    expect(count).toBe(4)
    await vi.advanceTimersByTimeAsync(19999)
    expect(count).toBe(4)
    fail = false
    hidden.mockReturnValue(true)
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(30000)
    expect(count).toBe(4)
    hidden.mockReturnValue(false)
    document.dispatchEvent(new Event('visibilitychange'))
    await settle()
    expect(count).toBe(5)
    const path = router.currentRoute.value.path
    await router.push('/')
    await vi.advanceTimersByTimeAsync(30000)
    expect(count).toBe(5)
    await router.push(path)
    await settle()
    expect(count).toBe(6)
    expect(field('筛选').value).toBe('目标')
    await type('刷新间隔', '0')
    await vi.advanceTimersByTimeAsync(30000)
    expect(count).toBe(6)
    expect(api.create).not.toHaveBeenCalled()
  } finally {
    vi.useRealTimers()
  }
})

it('危险操作只按文本展示命令，复制后仍需确认', async () => {
  const command = 'stop <b>target</b>'
  const writeText = vi.fn(async () => {})
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
  try {
    api.create = vi.fn(async (p, a, i) => done(p, a, i, { result: { text: '影响', command } }))
    await open('/action/db/kill?connection=1')
    await type('编号', '5')
    await click('预览影响')
    expect(root.querySelector('.command code')?.textContent).toBe(command)
    await click('⧉ 复制')
    expect(writeText).toHaveBeenCalledWith(command)
    expect(button('终止')?.disabled).toBe(true)
  } finally {
    Reflect.deleteProperty(navigator, 'clipboard')
  }
})

it('改密仅在确认时提交秘密，生成值隐藏、切换标签和提交后均清除', async () => {
  vi.mocked(api.plugins).mockResolvedValue({
    ...catalog,
    plugins: catalog.plugins.map((p) => ({
      ...p,
      actions: [
        ...p.actions,
        { ...base, id: 'preview', title: '预览', risk: 'safe', input_schema: none },
        {
          ...base,
          id: 'rotate',
          title: '修改密码',
          risk: 'dangerous',
          input_schema: none,
          implements: 'credential.rotate/v1',
          preview: 'preview',
        },
      ],
    })),
  })
  api.rotate = vi.fn(async (_id, _secrets, input) => done('db', 'rotate', input))
  const url = '/action/db/rotate?connection=1'
  await open(url)
  await click('预览影响')
  await type('确认名称', '生产库')
  await type('新密码', SECRET)
  await type('再次输入新密码', 'different')
  expect(button('修改密码')?.disabled).toBe(true)
  expect(root.textContent).toContain('两次输入不一致')
  await click('随机生成 24 位')
  const generated = field('新密码').value
  expect(generated).toHaveLength(24)
  expect(root.textContent).toContain(generated)
  expect(root.textContent).toContain('强度 · 强')
  await click('隐藏')
  expect(root.textContent).not.toContain(generated)
  await router.push('/connections/1')
  await settle()
  await router.push(url)
  await settle()
  expect(field('新密码')).toBeNull()
  await click('预览影响')
  expect(field('新密码').value).toBe('')
  await type('新密码', SECRET)
  await type('再次输入新密码', SECRET)
  await type('确认名称', '生产库')
  await click('修改密码')
  expect(api.rotate).toHaveBeenCalledWith(
    1,
    { password: SECRET },
    {},
    { name: '生产库', preview_task: 2 },
  )
  expect(field('新密码')).toBeNull()
  const visible =
    JSON.stringify([tasks, localStorage, sessionStorage, vi.mocked(api.create).mock.calls]) +
    root.innerHTML
  for (const value of [SECRET, generated]) expect(visible).not.toContain(value)
})

it('待确认时只提供手工测试，成功后才能选定', async () => {
  const failure = '权限不足。服务端拒绝了修改，请先测试原密码'
  const task = done('db', 'rotate', {}, { state: 'failed', error_message: failure })
  saved = [record({ rotation_task: task.id })]
  api.resolveRotation = vi.fn(async () => (saved[0] = record({ version: 2 })))
  await open('/connections/1')
  expect(root.textContent).toContain('密码待确认')
  expect(root.textContent).toContain(failure)
  expect(button('测试连接')).toBeUndefined()
  expect(button('删除')).toBeUndefined()
  expect(api.testConnection).not.toHaveBeenCalled()
  expect(button('选用新密码')?.disabled).toBe(true)
  await click('测试新密码')
  expect(api.testConnection).toHaveBeenCalledWith(1, 'staged')
  expect(button('选用原密码')?.disabled).toBe(true)
  await click('选用新密码')
  expect(api.resolveRotation).toHaveBeenCalledWith(1, 'staged', 1)
  expect(button('测试连接')).toBeDefined()
})
