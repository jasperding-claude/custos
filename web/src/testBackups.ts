import { vi, afterEach } from 'vitest'
import { createApp } from 'vue'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import { transport } from './session'
import App from './App.vue'
import Home from './Home.vue'
import { http } from './http'
import { type Backup, type Transport } from './api'

const file: Backup = {
  id: 11,
  plugin: 'generic',
  action: 'dump',
  connection_id: 1,
  current_connection_name: '新名称',
  connection_name: '旧名称',
  created_at: 1,
  size: 2048,
  files: [{ path: 'a', size: 2048, sha256: 'abcd' }],
  summary: { future: { field: 42 } },
  verified: true,
  verified_at: 2,
  tested_at: null,
  status: 'available',
  source: 'before_change',
  schedule_name: null,
  schedule_id: null,
  retain_until: 3,
  locked: false,
  version: 1,
  note: '',
  encrypted: false,
}
const schema = {
  type: 'object',
  properties: { artifact: { title: '副本', type: 'integer', format: 'custos-backup' } },
  required: ['artifact'],
}
const base = { connection: true, mobile: true, result_view: 'text', input_schema: schema }
let cleanup: () => void
afterEach(() => {
  vi.useRealTimers()
  cleanup()
  vi.restoreAllMocks()
})
const settle = () => new Promise((resolve) => setImmediate(resolve))
const main = () => document.querySelector('main')!
async function open(overrides: Partial<Transport> = {}, path = '/backups/1') {
  localStorage.clear()
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true
  }
  HTMLDialogElement.prototype.close = function () {
    this.open = false
    this.dispatchEvent(new Event('close'))
  }
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/', component: Home },
      { path: '/backups/:id?', component: Home },
      { path: '/action/:plugin/:action', component: Home },
      { path: '/:rest(.*)*', component: Home },
    ],
  })
  const api: Transport = {
    ...http,
    plugins: async () => ({
      plugins: [
        {
          id: 'generic',
          name: '通用',
          version: '1',
          actions: [
            {
              ...base,
              id: 'dump',
              title: '快照',
              implements: 'backup.create/v1',
              input_schema: { type: 'object', properties: {} },
              risk: 'caution',
            },
            { ...base, id: 'pre', title: '预览', risk: 'safe' },
            {
              ...base,
              id: 'recover',
              title: '回滚',
              risk: 'dangerous',
              preview: 'pre',
              implements: 'backup.restore/v1',
            },
            {
              ...base,
              id: 'check',
              title: '测试恢复',
              risk: 'caution',
              implements: 'backup.verify/v1',
            },
          ],
        },
      ],
      errors: [],
    }),
    tasks: async () => ({ items: [], next: null }),
    presets: async () => ({ items: [] }),
    history: async () => ({ items: [], next: null }),
    subscribe: () => () => {},
    connections: async () => ({
      items: [
        {
          id: 1,
          name: '新名称',
          environment: 'production',
          config: { host: 'example' },
          plugin: 'generic',
          version: 1,
          last_test: null,
          secrets: [],
        },
      ],
    }),
    schedules: async () => ({ items: [] }),
    backups: async () => ({ items: [file], next: null }),
    backup: async () => file,
    ...overrides,
  }
  await router.push(path)
  const root = document.body.appendChild(document.createElement('div'))
  const app = createApp(App)
  app.use(createPinia()).use(router).provide(transport, api).mount(root)
  cleanup = () => {
    app.unmount()
    root.remove()
  }
  await settle()
  return router
}
const button = (text: string) =>
  [...main().querySelectorAll('button')].find((b) => b.textContent?.trim() === text)!
async function click(text: string) {
  button(text).click()
  await settle()
}
async function change(el: HTMLInputElement | HTMLSelectElement, value: string) {
  el.value = value
  el.dispatchEvent(new Event(el.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }))
  await settle()
}
const field = (selector: string) => main().querySelector<HTMLInputElement>(selector)!

export { file, schema, base, settle, main, open, button, click, change, field }
