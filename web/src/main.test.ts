// @vitest-environment jsdom
import { it, expect, vi } from 'vitest'

it.each(['', '#/tasks/8'])(
  '启动应用优先打开链接 %s，否则恢复上次任务标签与主题，连接详情和编辑按编号请求',
  async (hash) => {
    vi.resetModules()
    history.replaceState(null, '', '/' + hash)
    const { http } = await import('./http')
    document.body.innerHTML = '<div id="app"></div>'
    localStorage.setItem('custos.theme', 'light')
    localStorage.setItem('custos.tabs', JSON.stringify([{ path: '/tasks/8' }, { path: '/audit' }]))
    localStorage.setItem('custos.current', hash ? '/audit' : '/tasks/8')
    const send = vi.fn(async (path: string) => {
      if (path === '/api/plugins')
        return Response.json({
          plugins: [
            {
              id: 'db',
              name: '库',
              actions: [],
              connection: { schema: { type: 'object', properties: {} } },
            },
          ],
          errors: [],
        })
      if (path === '/api/tasks/8')
        return Response.json({
          id: 8,
          action: '巡检',
          plugin: 'db',
          state: 'running',
          created_at: 1,
        })
      if (path === '/api/connections/5')
        return Response.json({
          id: 5,
          name: '演示库',
          plugin: 'db',
          config: {},
          secrets: [],
          environment: 'test',
        })
      return Response.json({ items: [], next: null })
    })
    vi.stubGlobal('fetch', send)
    vi.spyOn(http, 'subscribe').mockReturnValue(() => {})
    HTMLDialogElement.prototype.showModal = function () {
      this.open = true
    }
    HTMLDialogElement.prototype.close = function () {
      this.open = false
    }
    const app = await (await import('./main')).started
    try {
      const router = app.config.globalProperties.$router
      const flush = () => new Promise((resolve) => setImmediate(resolve))
      await flush()
      expect(document.documentElement.dataset.theme).toBe('light')
      expect(document.querySelector('main')?.textContent).toContain('#8 · 巡检')
      await router.push('/connections/5')
      await flush()
      expect(document.querySelector('main')?.textContent).toContain('演示库')
      send.mockClear()
      await router.push('/connections/5/edit')
      await flush()
      expect(send.mock.calls.map((c) => c[0])).toContain('/api/connections/5')
      expect(document.querySelector<HTMLInputElement>('[aria-label="名称"]')?.value).toBe('演示库')
    } finally {
      app.unmount()
      vi.restoreAllMocks()
      vi.unstubAllGlobals()
    }
  },
)
it('桌面启动时忽略损坏的标签记录，使用桌面服务和转发通道', async () => {
  vi.resetModules()
  history.replaceState(null, '', '/')
  localStorage.setItem('custos.tabs', '{')
  localStorage.setItem('custos.current', '/tasks/8')
  vi.stubGlobal('__TAURI_INTERNALS__', {})
  const { service, transport } = await import('./desktop')
  vi.spyOn(service, 'start').mockResolvedValue({ version: '1', expected: '1', running: true })
  vi.spyOn(transport, 'subscribe').mockReturnValue(() => {})
  vi.spyOn(transport, 'plugins').mockResolvedValue({ plugins: [], errors: [] })
  vi.spyOn(transport, 'connections').mockResolvedValue({ items: [] })
  vi.spyOn(transport, 'presets').mockResolvedValue({ items: [] })
  vi.spyOn(transport, 'tasks').mockResolvedValue({ items: [], next: null })
  document.body.innerHTML = '<div id="app"></div>'
  const app = await (await import('./main')).started
  try {
    await new Promise((resolve) => setImmediate(resolve))
    expect(service.start).toHaveBeenCalledOnce()
    expect(transport.plugins).toHaveBeenCalled()
    expect(document.querySelector('header')?.textContent).toContain('停止服务')
    expect(document.querySelector('main')?.textContent).toContain('最近失败的任务')
    expect(window.location.hash).toBe('#/')
  } finally {
    app.unmount()
    vi.restoreAllMocks()
    vi.unstubAllGlobals()
  }
})
