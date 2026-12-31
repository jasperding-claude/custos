// @vitest-environment jsdom
import { it, vi, expect, afterEach } from 'vitest'
import { createApp } from 'vue'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import { transport } from './session'
import App from './App.vue'
import Home from './Home.vue'
import { http } from './http'
import {
  ApiError,
  type Task,
  type Backup,
  type Schedule,
  type Transport,
  type Summary,
} from './api'
import { day, health } from './backups'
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
it('按能力预填目标与备份编号，确认预览及自动备份，显示跳转', async () => {
  const preview = {
    id: 20,
    state: 'succeeded',
    ended_at: 2,
    result: { text: '覆盖目标 A', backup_before: { action: 'dump' } },
  } as Task
  const done = {
    ...preview,
    id: 21,
    plugin: 'generic',
    action: 'recover',
    backup_before: 19,
    connection_id: 1,
  }
  const create = vi.fn(async (_: string, a: string) => (a === 'pre' ? preview : done))
  await open({ create, task: async (id) => (id === 20 ? preview : done) })
  await click('回滚…')
  expect(field('[aria-label="副本"]').value).toBe('11')
  expect(field('[aria-label="连接"]').value).toBe('1')
  await click('预览影响')
  const modal = main().querySelector('dialog[open]')!
  expect(modal.textContent).toContain('覆盖目标 A')
  expect(modal.textContent).toContain('先自动备份')
  expect(button('回滚').disabled).toBe(true)
  await change(field('[aria-label="确认名称"]'), '新名称')
  await click('回滚')
  expect(create).toHaveBeenLastCalledWith('generic', 'recover', { artifact: 11 }, 1, {
    name: '新名称',
    preview_task: 20,
  })
  expect(main().querySelector('a[href="/backups?backup=19"]')).toBeTruthy()
})
it('删除必须输入当前名称，锁定不能删，冲突不丢备注', async () => {
  let locked = true
  const remove = vi.fn(async () => {})
  await open({
    backup: async () => ({ ...file, locked }),
    deleteBackup: remove,
    patchBackup: async () => {
      throw new ApiError(409, 'backup_conflict', '冲突')
    },
  })
  await click('更多')
  expect(button('删除').disabled).toBe(true)
  expect(main().textContent).toContain('解除锁定后才能删除')
  await click('关闭')
  locked = false
  await click('更多')
  const input = field('dialog[open] input')
  await change(input, '草稿')
  await click('保存备注')
  expect(main().textContent).toContain('其他人修改')
  expect(input.value).toBe('草稿')
  await click('删除')
  await change(field('[aria-label="确认连接名称"]'), '旧名称')
  expect(button('确认删除').disabled).toBe(true)
  await change(field('[aria-label="确认连接名称"]'), '新名称')
  await click('确认删除')
  expect(remove).toHaveBeenCalledWith(11, '新名称')
})
it('计划规则双向转换并始终使用服务返回的时区和时间', async () => {
  const previewSchedule = vi.fn(async () => ({
    description: '测试规则',
    zone: 'UTC',
    next: [1234000],
  }))
  await open({ previewSchedule })
  await click('＋ 新增计划…')

  const rule = [...main().querySelectorAll('select')].find((s) => s.value === '每天')!

  for (const [text, kind] of [
    ['13 6 * * 3', '每周'],
    ['31 8 19 * *', '每月'],
    ['35 7 L * *', '每月'],
    ['27 */4 * * *', '每 N 小时'],
    ['12 23 * * *', '每天'],
  ]) {
    await change(rule, '自定义')
    await change(field('[placeholder="分 时 日 月 星期"]'), text)
    await change(rule, kind)
    await change(rule, '自定义')
    expect(field('[placeholder="分 时 日 月 星期"]').value).toBe(text)
  }
  await change(field('[placeholder="分 时 日 月 星期"]'), '0 1,2 * * *')
  expect([...rule.options].filter((o) => !o.disabled).map((o) => o.value)).toEqual(['自定义'])
  expect(main().textContent).toContain('测试规则 · UTC')
  expect(main().textContent).toContain('1970-01-01 00:20:34')
})
it('概况区分失败、缺失、校验失败、逾期、仅校验与长期未恢复验证', async () => {
  const plan = {
    name: '每晚',
    enabled: true,
    failures: 3,
    connection_id: 1,
    plugin: 'generic',
    action: 'dump',
    id: 3,
    next_at: 1,
    problem: { message: '重新选择' },
  } as Schedule
  const task = {
    id: 12,
    connection_id: 1,
    plugin: 'generic',
    action: 'dump',
    state: 'failed',
    created_at: 3,
  } as Summary
  await open(
    {
      schedules: async () => ({ items: [plan] }),
      tasks: async () => ({ items: [task], next: null }),
      backups: async () => ({
        items: [
          { ...file, status: 'missing' },
          { ...file, id: 9, status: 'corrupt' },
        ],
        next: null,
      }),
    },
    '/',
  )
  for (const text of [
    '文件缺失',
    '校验失败',
    '最近一次备份失败',
    '连续失败 3 次',
    '需要处理',
    '已逾期',
  ])
    expect(main().textContent).toContain(text)
  expect(health([], [], [], 0).summary).toContain('尚无成功')
  expect(health([file], [], [], 0).summary).toContain('仅校验')
  expect(health([{ ...file, tested_at: 2 }], [], [], 31 * day).summary).toContain('超过 30 天')
})
it('选择器分页，过滤其他插件并禁止选择缺失文件', async () => {
  await open(
    {
      backups: async (before) =>
        before
          ? { items: [file], next: null }
          : {
              items: [
                { ...file, id: 13, plugin: 'other' },
                { ...file, id: 12, status: 'missing' },
              ],
              next: 12,
            },
    },
    '/action/generic/check',
  )
  await click('加载更多备份')
  const select = main().querySelector<HTMLSelectElement>('[aria-label="副本"]')!
  expect([...select.options].map((o) => o.value)).toEqual(['', '12', '11'])
  expect(select.options[1].disabled).toBe(true)
  expect(select.options[2].textContent).toContain('KiB')
})
it.each([
  [[], '从未备份'],
  [[file], '仅校验文件'],
  [[{ ...file, tested_at: 2 }], '超过 30 天'],
  [[{ ...file, tested_at: Date.now() }], '没有自动备份计划'],
] as const)('总览使用当前备份的实际恢复验证时间 %s', async (items, text) => {
  await open({ backups: async () => ({ items: [...items], next: null }) }, '/')
  expect(main().textContent).toContain(text)
})
it('刷新保留选中、筛选、备注，已删除连接不会自动选中另一目标', async () => {
  const orphan = { ...file, current_connection_name: null }
  await open({
    backups: async () => ({ items: [file, { ...orphan, id: 9 }], next: null }),
    backup: async () => orphan,
  })
  await change(field('[aria-label="筛选备份状态"]'), 'available')
  const row = main().querySelector<HTMLElement>('tr[data-row="9"]')!
  row.click()
  row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
  await settle()
  const input = field('dialog[open] input')
  await change(input, '草稿')
  document.querySelector<HTMLButtonElement>('[aria-label="刷新当前视图"]')!.click()
  await settle()
  expect(field('dialog[open] input').value).toBe('草稿')
  expect(row.getAttribute('aria-selected')).toBe('true')
  expect(field('[aria-label="筛选备份状态"]').value).toBe('available')
  await click('关闭')
  row.querySelector('button')!.click()
  await settle()
  expect(field('[aria-label="连接"]').value).toBe('请选择')
  expect(main().textContent).toContain('原来的连接已删除')
})
it('保存计划区分名称重复和版本冲突，并保留当前输入', async () => {
  const previewSchedule = async () => ({ description: '测试规则', zone: 'UTC', next: [1234000] })
  const createSchedule = vi
    .fn()
    .mockRejectedValueOnce(new ApiError(409, 'schedule_exists', ''))
    .mockRejectedValueOnce(new ApiError(409, 'schedule_conflict', ''))
  await open({ previewSchedule, createSchedule })
  await click('＋ 新增计划…')
  const name = field('.editor input[autofocus]')
  await change(name, '规则一')
  await click('保存计划')
  expect(main().textContent).toContain('计划名称重复')
  await click('保存计划')
  expect(main().textContent).toContain('其他人修改')
  expect(name.value).toBe('规则一')
})

it('恢复结论同时考虑备份年龄、实际验证和计划执行情况', async () => {
  await open()
  const now = day * 100
  const recent = { ...file, tested_at: now, created_at: now - 13 * 3600000 }
  const plan = {
    enabled: true,
    next_at: now + day,
    updated_at: 0,
    last_run: { kind: 'scheduled', state: 'succeeded', created_at: 1, scheduled_at: 1 },
  } as Schedule
  expect(health([recent], [], [plan], now).title).toBe('最近备份 13 小时前，可恢复')
  expect(health([{ ...recent, tested_at: null }], [], [plan], now).title).toContain(
    '最近备份 13 小时前，尚未恢复验证',
  )
  const old = { ...recent, created_at: now - 9 * day }
  const stale = health([old], [], [{ ...plan, enabled: false }], now)
  expect(stale.warnings).toEqual(['没有自动备份计划', '已 9 天没有备份'])
  expect(stale.title).not.toContain('可恢复')
  expect(health([old], [], [plan], now).warnings).toEqual([])
  expect(health([old], [], [{ ...plan, last_run: null }], now).warnings).toContain(
    '已 9 天没有备份',
  )
})

it('新备份计划默认保留七份和七天，清空后明确提示不限', async () => {
  await open({ previewSchedule: async () => ({ description: '每天', zone: 'UTC', next: [1234] }) })
  await click('＋ 新增计划…')
  const inputs = [...main().querySelectorAll<HTMLInputElement>('.editor input[type=number]')]
  expect(inputs.map((i) => i.value)).toEqual(['7', '7'])
  for (const input of inputs) await change(input, '')
  expect(main().textContent).toContain('未设置保留上限')
})

it('首页与备份页共享分页，空闲一分钟更新首页，十分钟和手动刷新时重读全部', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] })
  const backups = vi.fn(async (before?: number) =>
    before ? { items: [{ ...file, id: 8 }], next: null } : { items: [file], next: 11 },
  )
  const subscribe = vi.fn<Transport['subscribe']>(() => () => {})
  const router = await open({ backups, subscribe }, '/')
  expect(backups).toHaveBeenCalledTimes(2)
  await router.push('/backups/1')
  await settle()
  await vi.advanceTimersByTimeAsync(59000)
  expect(backups).toHaveBeenCalledTimes(2)
  await vi.advanceTimersByTimeAsync(1000)
  expect(backups).toHaveBeenCalledTimes(3)
  expect(main().querySelector('[data-row="8"]')).toBeTruthy()
  await vi.advanceTimersByTimeAsync(540000)
  expect(backups).toHaveBeenCalledTimes(13)
  subscribe.mock.calls[0][0].event({
    id: 1,
    task_id: 2,
    kind: 'state',
    created_at: 1,
    payload: { state: 'succeeded' },
  })
  await settle()
  expect(backups).toHaveBeenCalledTimes(14)
  document.querySelector<HTMLButtonElement>('[aria-label="刷新当前视图"]')!.click()
  await settle()
  expect(backups).toHaveBeenCalledTimes(16)
})
