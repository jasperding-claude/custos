// @vitest-environment jsdom
import { it, expect, vi, afterEach } from 'vitest'
import {
  api,
  observer,
  open,
  done,
  root,
  settle,
  click,
  router,
  key,
  field,
  button,
} from './testWorkspace'
import type { Entry, Transport } from './api'
import { capacity } from './history'
afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})
const entry = (id: number, kind = 'log'): Entry => ({
  id,
  kind,
  task_id: 1,
  created_at: id,
  payload: { message: '消息' + id },
})
const main = () => root.querySelector('main')!
it('分页、事件合并刷新和重置后恢复最新任务，显示队列统计', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const old = done('db', 'view', {})
  const latest = done('db', 'check', {}, { connection_id: 1 })
  api.tasks = vi.fn<Transport['tasks']>().mockImplementation(async (before) => ({
    items: before ? [old] : [latest],
    next: before ? null : 2,
    running: 3,
    queued: 4,
  }))
  await open('/tasks')
  expect(main().textContent).toContain('#2 · 检查')
  expect(root.querySelector('footer')?.textContent).toContain('3 运行 / 4 排队')
  await click('更早任务')
  expect(main().textContent).toContain('#1 · 概况')
  await click('最新任务')
  expect(main().textContent).toContain('#2 · 检查')
  await click('更早任务')
  vi.mocked(api.tasks).mockClear()
  observer.event(entry(1, 'state'))
  observer.event(entry(2, 'state'))
  await vi.advanceTimersByTimeAsync(200)
  expect(api.tasks).toHaveBeenCalledTimes(2)
  expect(api.tasks).toHaveBeenLastCalledWith(2)
  observer.reset()
  await settle()
  expect(main().textContent).toContain('#2 · 检查')
  expect(main().textContent).not.toContain('#1 · 概况')
  main()
    .querySelector('tbody tr')!
    .dispatchEvent(new MouseEvent('contextmenu', { bubbles: true }))
  await settle()
  main().querySelector<HTMLButtonElement>('dialog[open] button:last-child')!.click()
  await settle()
  expect(router.currentRoute.value.path).toBe('/tasks/2')
  expect(root.querySelector('.production')).toBeTruthy()
})
it('列表、详情和日志读取失败分别显示原因，重连后取消失败可重试', async () => {
  vi.mocked(api.tasks).mockRejectedValue(new Error('任务列表不可用'))
  await open('/tasks')
  expect(main().textContent).toContain('任务列表不可用')
  vi.mocked(api.task).mockRejectedValueOnce(new Error('任务不存在'))
  await router.push('/tasks/1')
  await settle()
  expect(main().textContent).toContain('任务不存在')
  const task = done('db', 'view', {}, { state: 'running', ended_at: null, backup_before: 3 })
  api.history = vi.fn().mockRejectedValue(new Error('历史读取失败'))
  observer.status('已连接')
  await settle()
  expect(root.querySelector('#output')?.textContent).toContain('历史读取失败')
  expect(main().textContent).toContain('自动备份任务 #3')
  api.cancel = vi.fn().mockRejectedValueOnce(new Error('无法取消')).mockResolvedValueOnce(undefined)
  await click('取消任务')
  expect(main().textContent).toContain('无法取消')
  task.state = 'cancelled'
  await click('取消任务')
  expect(main().textContent).toContain('已取消')
  expect(button('取消任务')).toBeUndefined()
})
it('拖动和按键调整日志高度，窄屏自动折叠，复制失败可手动复制，积压截断清除旧详情', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
  const phone = new EventTarget(),
    narrow = new EventTarget()
  vi.stubGlobal('matchMedia', (q: string) => (q.includes('639') ? phone : narrow))
  const writeText = vi.fn().mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error())
  vi.stubGlobal('navigator', { clipboard: { writeText } })
  done('db', 'view', {})
  api.history = async () => ({ items: [entry(1)], next: null })
  await open('/tasks/1')
  observer.status('已连接')
  await settle()
  const panel = root.querySelector('#output')!
  const divider = field('调整输出高度')
  divider.setPointerCapture = vi.fn()
  divider.hasPointerCapture = () => true
  divider.dispatchEvent(new MouseEvent('pointerdown', { clientY: 100 }))
  divider.dispatchEvent(new MouseEvent('pointermove', { clientY: 56 }))
  key(divider, 'ArrowDown')
  await settle()
  expect(divider.getAttribute('aria-valuenow')).toBe('154')
  const media = (matches: boolean) => Object.assign(new Event('change'), { matches })
  phone.dispatchEvent(media(true))
  await settle()
  const line = panel.querySelector<HTMLButtonElement>('.logs button')!
  expect(line.style.height).toBe('44px')
  line.click()
  const copy = panel.querySelector<HTMLButtonElement>('.tools button:last-child')!
  copy.click()
  await settle()
  expect(writeText).toHaveBeenCalledWith(line.textContent?.trim())
  expect(panel.textContent).toContain('已复制')
  copy.click()
  await settle()
  expect(panel.textContent).toContain('无法访问剪贴板，请手动复制')
  expect(field('日志内容').value).toContain('消息1')
  expect(panel.querySelector('pre')?.textContent).toContain('消息1')
  for (let id = 2; id <= 2 * capacity + 2; id++) observer.event(entry(id))
  await vi.advanceTimersByTimeAsync(100)
  expect(panel.textContent).toContain('输出已截断')
  expect(panel.querySelector('pre')).toBeNull()
  expect(field('日志内容').value).toContain('消息' + (2 * capacity + 2))
  narrow.dispatchEvent(media(true))
  await settle()
  expect(panel.querySelector('.logs')).toBeNull()
})
