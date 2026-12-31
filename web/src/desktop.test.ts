// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { createApp, nextTick } from 'vue'
const core = vi.hoisted(() => ({
  invoke: vi.fn(),
  channels: [] as { onmessage: (v: ArrayBuffer) => void }[],
}))
vi.mock('@tauri-apps/api/core', () => ({
  invoke: core.invoke,
  Channel: class {
    onmessage = () => {}
    constructor() {
      core.channels.push(this)
    }
  },
}))
vi.mock('./App.vue', () => ({
  default: { template: '<div class="page">应用<slot name="actions" /></div>' },
}))
import { send, transport } from './desktop'
import Desktop from './Desktop.vue'
const bytes = (s: string) => new TextEncoder().encode(s).buffer as ArrayBuffer
beforeEach(() => {
  core.channels.length = 0
  core.invoke.mockReset()
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true
  }
  HTMLDialogElement.prototype.close = function () {
    this.open = false
  }
})
afterEach(() => {
  vi.useRealTimers()
  document.body.innerHTML = ''
})

it('经命令转发请求，并保留服务端的错误', async () => {
  core.invoke.mockResolvedValueOnce({ status: 201, body: '{"id":1}' })
  await expect(transport.create('p', 'a', { x: 1 })).resolves.toEqual({ id: 1 })
  expect(core.invoke).toHaveBeenCalledWith('api', {
    method: 'POST',
    path: 'tasks',
    body: '{"plugin":"p","action":"a","input":{"x":1}}',
  })
  core.invoke.mockResolvedValueOnce({
    status: 422,
    body: '{"error":{"code":"invalid_input","message":"m","path":"/x","rule":"type"}}',
  })
  await expect(transport.create('p', 'a', {})).rejects.toMatchObject({
    status: 422,
    path: '/x',
  })
  core.invoke.mockRejectedValueOnce({ code: 'offline', message: '' })
  await expect(transport.task(1)).rejects.toMatchObject({ code: 'offline' })
})

it('事件流断开后续传，取消订阅时释放连接', async () => {
  vi.useFakeTimers()
  core.invoke.mockImplementation(async (name: string) =>
    name === 'open_events' ? { status: 200, body: '', id: core.channels.length } : undefined,
  )
  const observer = { event: vi.fn(), reset: vi.fn(), status: vi.fn() }
  const stop = transport.subscribe(observer)
  await vi.advanceTimersByTimeAsync(0)
  core.channels[0].onmessage(bytes('id: 7\ndata: {"i'))
  core.channels[0].onmessage(bytes('d":7}\n\n'))
  await vi.advanceTimersByTimeAsync(0)
  expect(observer.event).toHaveBeenCalledWith({ id: 7 })
  core.channels[0].onmessage(new ArrayBuffer(0))
  await vi.advanceTimersByTimeAsync(1000)
  const opened = core.invoke.mock.calls.filter((c) => c[0] === 'open_events')
  expect(opened.map((c) => c[1].last)).toEqual([null, '7'])
  expect(core.invoke).not.toHaveBeenCalledWith('close_events', { id: 1 })
  stop()
  await vi.advanceTimersByTimeAsync(0)
  expect(core.invoke).toHaveBeenCalledWith('close_events', { id: 2 })
})

it('建立连接期间取消，连接建立后立即关闭', async () => {
  let open!: (v: unknown) => void
  core.invoke.mockReturnValueOnce(new Promise((r) => (open = r)))
  const controller = new AbortController()
  const response = send('events', { signal: controller.signal })
  controller.abort()
  open({ status: 200, body: '', id: 5 })
  await expect((await response).body!.getReader().read()).rejects.toThrow()
  expect(core.invoke).toHaveBeenLastCalledWith('close_events', { id: 5 })
})

const flush = async () => {
  for (let i = 0; i < 6; i++) await nextTick()
}
function mount() {
  const root = document.body.appendChild(document.createElement('div'))
  createApp(Desktop).mount(root)
  const click = async (text: string) => {
    const all = Array.from(document.querySelectorAll('button'))
    all.find((b) => b.textContent?.trim() === text)!.click()
    await flush()
  }
  return { root, click }
}
const up = { running: true, version: '1', expected: '1' }

it('启动失败可重试，停止后不自动启动', async () => {
  core.invoke.mockRejectedValueOnce({
    message: '磁盘已满',
    log: '/x/custosd.log',
  })
  const { root, click } = mount()
  expect(root.textContent).toContain('正在启动')
  await flush()
  expect(root.textContent).toContain('磁盘已满')
  expect(root.textContent).toContain('/x/custosd.log')
  core.invoke.mockResolvedValueOnce(up)
  await click('重试')
  expect(root.textContent).toContain('应用')
  core.invoke.mockResolvedValueOnce({ ...up, running: false, version: null })
  await click('停止服务')
  expect(root.textContent).toContain('服务已停止')
  expect(core.invoke).toHaveBeenCalledTimes(3)
})

it('版本不同时提示，有任务时确认后才重启', async () => {
  core.invoke.mockResolvedValueOnce({ ...up, version: '0' })
  const { root, click } = mount()
  await flush()
  expect(root.textContent).toContain('与应用版本')
  const page = root.querySelector('.page')
  core.invoke.mockRejectedValueOnce({
    code: 'active_tasks',
    message: '还有 2 个任务未完成',
  })
  await click('重启服务')
  const dialog = root.querySelector('dialog')!
  expect(dialog.open).toBe(true)
  expect(dialog.textContent).toContain('还有 2 个任务')
  expect(root.textContent).toContain('应用')
  await click('取消')
  expect(dialog.open).toBe(false)
  expect(root.querySelector('.page')).toBe(page)
  expect(core.invoke).toHaveBeenLastCalledWith('service_restart', {
    confirmed: false,
  })
  core.invoke.mockResolvedValueOnce(up)
  await click('仍要重启')
  expect(core.invoke).toHaveBeenLastCalledWith('service_restart', {
    confirmed: true,
  })
  expect(root.textContent).not.toContain('与应用版本')
})

it('实时视图经转发器请求，断开时释放正在等待的 HTTP 请求', async () => {
  const controller = new AbortController()
  core.invoke.mockResolvedValueOnce({
    status: 200,
    body: '{"output":{},"events":[],"truncated":false}',
  })
  const reply = transport.view('db.test', 'live', 1, { n: 2 }, controller.signal)
  expect(core.invoke).toHaveBeenCalledWith(
    'cancellable_api',
    expect.objectContaining({
      path: 'views/db.test/live',
      method: 'POST',
      body: '{"connection_id":1,"input":{"n":2}}',
    }),
  )
  controller.abort()
  const channel = core.invoke.mock.calls[0][1].cancellation as {
    onmessage: (id: number) => void
  }
  channel.onmessage(3)
  expect(core.invoke).toHaveBeenCalledWith('close_events', { id: 3 })
  await reply
})

it('下载只传编号与取消通道，取消请求在通道建立后仍有效', async () => {
  const controller = new AbortController()
  core.invoke.mockImplementationOnce(async (_, args) => {
    controller.abort()
    args.cancellation.onmessage(42)
    throw { message: '下载已取消' }
  })
  await expect(transport.download(7, 2, controller.signal)).rejects.toThrow('下载已取消')
  expect(core.invoke).toHaveBeenNthCalledWith(1, 'download_backup', {
    id: 7,
    index: 2,
    offset: -new Date().getTimezoneOffset(),
    cancellation: core.channels[0],
  })
  expect(core.invoke).toHaveBeenNthCalledWith(2, 'close_events', { id: 42 })
})
it('启动时阻止刷新，取消停止确认后服务仍可用，停止失败时重新核对状态', async () => {
  core.invoke.mockResolvedValueOnce(up)
  const { root, click } = mount()
  const event = new KeyboardEvent('keydown', { key: 'r', ctrlKey: true, cancelable: true })
  window.dispatchEvent(event)
  expect(event.defaultPrevented).toBe(true)
  await flush()
  core.invoke.mockRejectedValueOnce({ code: 'active_tasks', message: '有任务未完成' })
  await click('停止服务')
  const dialog = root.querySelector('dialog')!
  expect(dialog.textContent).toContain('有任务未完成')
  dialog.dispatchEvent(new Event('cancel', { cancelable: true }))
  expect(dialog.open).toBe(false)
  core.invoke.mockRejectedValueOnce({ message: '停止超时' }).mockResolvedValueOnce(up)
  await click('停止服务')
  expect(core.invoke).toHaveBeenLastCalledWith('service_status')
  expect(root.textContent).toContain('停止超时')
  expect(root.querySelector('.page')).toBeTruthy()
})
it('桌面下载完成后提示校验成功', async () => {
  core.invoke.mockResolvedValueOnce(undefined)
  await expect(transport.download(3, 1, new AbortController().signal)).resolves.toBe(
    '文件已保存，SHA-256 校验通过',
  )
  expect(core.invoke).toHaveBeenCalledWith(
    'download_backup',
    expect.objectContaining({ id: 3, index: 1 }),
  )
})
