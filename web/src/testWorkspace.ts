import { afterEach, beforeEach, vi } from 'vitest'
import { createApp, nextTick } from 'vue'
import { createMemoryHistory, createRouter } from 'vue-router'
import { createPinia } from 'pinia'
import {
  ApiError,
  type Catalog,
  type Draft,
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
      { path: '/backups/:id?', component: Home },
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

function key(target: EventTarget, key: string, options: KeyboardEventInit = {}) {
  const e = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, key, ...options })
  target.dispatchEvent(e)
  return e.defaultPrevented
}

export {
  base,
  none,
  catalog,
  saved,
  tasks,
  api,
  observer,
  root,
  router,
  stop,
  seen,
  record,
  done,
  settle,
  open,
  field,
  type,
  button,
  click,
  key,
}
