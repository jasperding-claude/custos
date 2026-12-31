// @vitest-environment jsdom
import { afterEach, it, expect, vi } from 'vitest'
import {
  api,
  open,
  root,
  router,
  settle,
  field,
  key,
  catalog,
  type,
  click,
  saved,
} from './testWorkspace'
afterEach(() => {
  vi.unstubAllGlobals()
})
it.each(['connections', 'presets', 'plugins', 'tasks'] as const)(
  '%s 加载失败后刷新清除提示',
  async (name) => {
    const original = api[name]
    Object.assign(api, { [name]: vi.fn().mockRejectedValue(new Error(name + ' 不可用')) })
    await open('/connections')
    expect(root.querySelector('.column > .error')?.textContent).toContain(name + ' 不可用')
    Object.assign(api, { [name]: original })
    field('刷新当前视图').click()
    await settle()
    expect(root.querySelector('.column > .error')).toBeNull()
  },
)
it('禁用本地存储仍可显示插件错误和连接指标，密码待确认时提供处理入口', async () => {
  vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
    throw new Error('denied')
  })
  vi.mocked(api.plugins).mockResolvedValue({
    plugins: [{ ...catalog.plugins[0], metrics: 'stats' }],
    errors: [{ path: 'bad.plugin', message: '加载失败', code: 'bad' }],
  })
  const items = saved
  items[0].metrics_enabled = true
  items.push({ ...items[0], id: 2, name: '备用', rotation_task: 9 })
  api.metrics = vi.fn().mockResolvedValue({
    now: 10,
    series: [{ id: 'x', title: '负载', max: 10, unit: '个', points: [[10, 9, true]] }],
  })
  await open('/')
  expect(root.querySelector('main')?.textContent).toContain('bad.plugin · 加载失败')
  expect(root.querySelector('.trend.warn')?.textContent).toContain('9/10')
  expect(root.querySelector('main [href="/connections/2"].button')?.textContent).toContain('处理')
  expect(api.metrics).toHaveBeenCalledTimes(1)
})
it('导航抽屉管理焦点，方向键访问分组，查找网络图并编辑后提交', async () => {
  const narrow = new EventTarget()
  vi.stubGlobal('matchMedia', () => narrow)
  const action = {
    ...catalog.plugins[0].actions[0],
    connection: false,
    input_schema: {
      type: 'object',
      properties: { graph: { type: 'object', format: 'custos-topology' } },
    },
  }
  const preset = {
    id: 5,
    plugin: 'net',
    action: 'check',
    version: 1,
    name: '机房图',
    created_at: 1,
    updated_at: 1,
    input: { graph: { nodes: [{ id: 'local', kind: 'local', label: '本机' }], edges: [] } },
  }
  api.presets = async () => ({ items: [preset] })
  api.preset = async () => preset
  vi.mocked(api.plugins).mockResolvedValue({
    errors: [],
    plugins: ['net', 'custos.netdiag'].map((id) => ({
      id,
      name: id,
      version: '1',
      actions: [action],
    })),
  })
  await open('/')
  const menu = field('导航')
  menu.click()
  await settle()
  expect(document.activeElement?.getAttribute('title')).toBe('总览')
  expect(key(document.activeElement!, 'Tab')).toBe(false)
  const move = async (name: string) => {
    key(document.activeElement!, name)
    await settle()
    return document.activeElement?.getAttribute('title')
  }
  expect(await move('End')).toBe('审计')
  expect(await move('ArrowUp')).toBe('任务记录')
  expect(await move('Home')).toBe('总览')
  await move('ArrowDown')
  expect(await move('ArrowRight')).toBe('生产库')
  expect(await move('ArrowLeft')).toBe('生产环境')
  await move('ArrowLeft')
  expect(root.querySelector('nav [title="生产库"]')).toBeNull()
  root.querySelector<HTMLElement>('[title="网络图"] .arrow')!.click()
  await settle()
  expect(root.querySelector('nav [title="机房图"]')).toBeNull()
  menu.click()
  await settle()
  expect(document.activeElement).toBe(menu)
  menu.click()
  await settle()
  narrow.dispatchEvent(new Event('change'))
  await settle()
  expect(menu.getAttribute('aria-expanded')).toBe('false')
  field('查找').click()
  await settle()
  const input = field('搜索')
  key(input, 'ArrowDown')
  await settle()
  expect(input.getAttribute('aria-activedescendant')).toBe('choice-1')
  key(input, 'ArrowUp')
  await settle()
  expect(input.getAttribute('aria-activedescendant')).toBe('choice-0')
  root.querySelector<HTMLElement>('#choice-1')!.click()
  await settle()
  expect(router.currentRoute.value.fullPath).toBe('/action/net/check?preset=5')
  await type('新节点地址', 'db.test')
  await click('添加目标')
  await click('执行动作')
  expect(api.create).toHaveBeenCalledWith(
    'net',
    'check',
    expect.objectContaining({
      graph: expect.objectContaining({
        nodes: expect.arrayContaining([expect.objectContaining({ address: 'db.test' })]),
      }),
    }),
    undefined,
    undefined,
  )
})
it('桌面按数字切换标签，滚轮横移，移动和桌面关闭按钮同步更新标签', async () => {
  vi.stubGlobal('__TAURI_INTERNALS__', {})
  await open('/')
  await router.push('/tasks')
  await router.push('/audit')
  await settle()
  expect(key(window, '9', { ctrlKey: true })).toBe(false)
  expect(key(window, '2', { ctrlKey: true })).toBe(true)
  await settle()
  expect(router.currentRoute.value.path).toBe('/tasks')
  const tabs = root.querySelector<HTMLElement>('.tabs')!
  Object.defineProperty(tabs, 'scrollWidth', { value: 800 })
  tabs.dispatchEvent(new WheelEvent('wheel', { deltaY: 40, cancelable: true }))
  expect(tabs.scrollLeft).toBe(40)
  tabs.querySelector<HTMLButtonElement>('[aria-label="关闭 审计"]')!.click()
  await settle()
  expect(tabs.textContent).not.toContain('审计')
  field('导航').click()
  await settle()
  root.querySelector<HTMLButtonElement>('.mobile-tabs [aria-label="关闭 任务记录"]')!.click()
  await settle()
  expect(router.currentRoute.value.path).toBe('/')
})
it('恢复滚动位置后手动滚动停止自动定位', async () => {
  const disconnect = vi.fn(),
    observe = vi.fn()
  vi.stubGlobal(
    'ResizeObserver',
    class {
      disconnect = disconnect
      observe = observe
    },
  )
  localStorage.setItem('custos.tabs', JSON.stringify([{ path: '/tasks', scroll: 120 }]))
  await open('/tasks')
  const panel = root.querySelector('main')!
  expect(observe).toHaveBeenCalledWith(panel.firstElementChild)
  expect(panel.scrollTop).toBe(120)
  for (const event of ['wheel', 'touchstart']) {
    disconnect.mockClear()
    panel.dispatchEvent(new Event(event))
    expect(disconnect).toHaveBeenCalledOnce()
  }
})
