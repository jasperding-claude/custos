import { afterEach, expect, it, vi } from 'vitest'
import { createTransport, http, parser } from './http'
import { ApiError } from './api'
const encode = (s: string) => new TextEncoder().encode(s)
it('逐字节切开 UTF-8、CRLF、心跳和多行数据', () => {
  const emit = vi.fn(),
    push = parser(emit)
  for (const b of encode(': alive\r\n\r\nid: 7\r\ndata: 中文\r\ndata:  第二行\r\n\r\ndata: 半条'))
    push(Uint8Array.of(b))
  expect(emit.mock.calls).toEqual([['7', '中文\n 第二行']])
})
function setup() {
  vi.useFakeTimers()
  const fetch = vi.fn<typeof globalThis.fetch>()
  vi.stubGlobal('fetch', fetch)
  const observer = { event: vi.fn(), reset: vi.fn(), status: vi.fn() }
  return { fetch, observer }
}
afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
})
const tick = (ms = 0) => vi.advanceTimersByTimeAsync(ms)
const ahead = () => Response.json({ error: { code: 'event_cursor_ahead' } }, { status: 409 })
it('退避、断线续传、去重、重置后从零开始，401 停止重试', async () => {
  const { fetch, observer } = setup()
  const entry = 'id: 12\ndata: {"id":12}\n\n'
  fetch
    .mockRejectedValueOnce(new Error())
    .mockRejectedValueOnce(new Error())
    .mockResolvedValueOnce(new Response(entry + entry))
    .mockResolvedValueOnce(ahead())
    .mockResolvedValueOnce(new Response('', { status: 401 }))
  const stop = http.subscribe(observer)
  await tick(2999)
  expect(fetch).toHaveBeenCalledTimes(2)
  await tick(1)
  expect(fetch.mock.calls[0][1]?.headers).toEqual({})
  expect(observer.event).toHaveBeenCalledTimes(1)
  await tick(1000)
  expect(fetch.mock.calls[3][1]?.headers).toEqual({ 'Last-Event-ID': '12' })
  expect(observer.reset).toHaveBeenCalledOnce()
  await tick(120000)
  expect(fetch.mock.calls[4][1]?.headers).toEqual({ 'Last-Event-ID': '0' })
  expect(fetch).toHaveBeenCalledTimes(5)
  expect(observer.status).toHaveBeenLastCalledWith(expect.stringContaining('令牌无效'))
  stop()
})
it('重复游标错误不会循环', async () => {
  const { fetch, observer } = setup()
  fetch.mockImplementation(async () => ahead())
  const stop = http.subscribe(observer)
  await tick(120000)
  expect(fetch).toHaveBeenCalledTimes(2)
  stop()
})
it('心跳续期，静默超时及重新可见时恢复，关闭后停止', async () => {
  const { fetch, observer } = setup()
  const doc = Object.assign(new EventTarget(), { visibilityState: 'visible' })
  vi.stubGlobal('document', doc)
  let send: (s: string) => void
  fetch.mockImplementation(
    async (_, init) =>
      new Response(
        new ReadableStream({
          start(c) {
            send = (s) => c.enqueue(encode(s))
            init?.signal?.addEventListener('abort', () => c.error(new Error()))
          },
        }),
      ),
  )
  const stop = http.subscribe(observer)
  await tick(30000)
  send!(': heartbeat\n\n')
  await tick(39999)
  expect(fetch).toHaveBeenCalledTimes(1)
  await tick(1001)
  expect(fetch).toHaveBeenCalledTimes(2)
  doc.dispatchEvent(new Event('visibilitychange'))
  await tick(2000)
  expect(fetch).toHaveBeenCalledTimes(3)
  stop()
  await tick(80000)
  expect(fetch).toHaveBeenCalledTimes(3)
})
it('统一请求错误并保留 JSON Pointer', async () => {
  const { fetch } = setup()
  fetch.mockResolvedValueOnce(
    Response.json(
      {
        error: {
          message: '无效',
          code: 'invalid_input',
          path: '/a',
          rule: 'minimum',
        },
      },
      { status: 422 },
    ),
  )
  await expect(http.create('p', 'a', {})).rejects.toEqual(
    new ApiError(422, 'invalid_input', '无效', '/a', 'minimum', {
      message: '无效',
      code: 'invalid_input',
      path: '/a',
      rule: 'minimum',
    } as object),
  )
})
it('查询参数只含已设置的条件', async () => {
  const send = vi.fn(async () => new Response('{}'))
  const api = createTransport(send)
  await api.tasks()
  await api.tasks(3, 1)
  await api.audit({ event: 'task.created', connection_id: undefined })
  expect(send.mock.calls.map((c) => (c as unknown[])[0])).toEqual([
    'tasks',
    'tasks?before=3&connection_id=1',
    'audit?event=task.created',
  ])
})
it('成功响应被截断时给出明确错误', async () => {
  const { fetch } = setup()
  fetch.mockResolvedValueOnce(new Response('{"items":'))
  await expect(http.plugins()).rejects.toMatchObject({
    code: 'invalid_response',
    message: '服务响应不完整',
  })
})
it('退避中切回页面立即重连并取消原定重试', async () => {
  const { fetch, observer } = setup()
  const doc = Object.assign(new EventTarget(), { visibilityState: 'visible' })
  vi.stubGlobal('document', doc)
  fetch.mockRejectedValueOnce(new Error()).mockResolvedValueOnce(new Response('', { status: 401 }))
  const stop = http.subscribe(observer)
  await tick()
  expect(observer.status).toHaveBeenLastCalledWith('正在重连')
  doc.dispatchEvent(new Event('visibilitychange'))
  expect(fetch).toHaveBeenCalledTimes(2)
  await tick(2000)
  expect(fetch).toHaveBeenCalledTimes(2)
  stop()
})
function requests() {
  const sent: unknown[] = []
  const api = createTransport(async (path, init) => {
    sent.push([
      init?.method ?? 'GET',
      path,
      ...(typeof init?.body === 'string' ? [JSON.parse(init.body)] : []),
    ])
    return Response.json({})
  })
  return { api, sent }
}
it('备份操作使用版本、确认名和文件序号，预检成功才交给浏览器', async () => {
  const { api, sent } = requests()
  const link = { href: '', download: 'none', click: vi.fn() }
  vi.stubGlobal('document', { createElement: () => link })
  await api.backup(4)
  await api.patchBackup(4, 2, { locked: true })
  await api.verifyBackup(4)
  await expect(api.download(4, 1, new AbortController().signal)).resolves.toContain('已交给浏览器')
  expect(link.href).toBe('/api/backups/4/files/1')
  expect(link.download).toBe('')
  expect(link.click).toHaveBeenCalledOnce()
  await api.deleteBackup(4, '库')
  expect(sent).toEqual([
    ['GET', 'backups/4'],
    ['PATCH', 'backups/4', { version: 2, locked: true }],
    ['POST', 'backups/4/verify'],
    ['HEAD', 'backups/4/files/1'],
    ['DELETE', 'backups/4', { name: '库' }],
  ])
})
it('调度请求保留时区、策略、版本和历史游标', async () => {
  const { api, sent } = requests()
  const rule = { cron: '0 1 * * *', zone: 'Asia/Shanghai' }
  const plan = {
    ...rule,
    name: '每日',
    connection_id: 2,
    input: {},
    enabled: true,
    catch_up: false,
    keep_count: 7,
    keep_days: null,
  }
  await api.previewSchedule(rule.cron, rule.zone)
  await api.createSchedule('p', 'a', plan)
  await api.updateSchedule(3, 5, plan)
  await api.runSchedule(3)
  await api.runs(3, 18)
  await api.deleteSchedule(3, 6)
  expect(sent).toEqual([
    ['POST', 'schedules/preview', rule],
    ['POST', 'schedules', { plugin: 'p', action: 'a', ...plan }],
    ['PUT', 'schedules/3', { version: 5, ...plan }],
    ['POST', 'schedules/3/run'],
    ['GET', 'schedules/3/runs?before=18'],
    ['DELETE', 'schedules/3?version=6'],
  ])
})
it('取消与历史使用任务编号，配置更新与删除携带版本', async () => {
  const { api, sent } = requests()
  const content = { plugin: 'p', action: 'a', name: 'x', input: { v: 1 } }
  await api.cancel(7)
  await api.history(7, 10, 50)
  await api.presets()
  await api.preset(8)
  await api.createPreset(content, 4)
  await api.updatePreset(8, 2, 'y', {}, 4)
  await api.deletePreset(8, 3)
  expect(sent).toEqual([
    ['POST', 'tasks/7/cancel'],
    ['GET', 'tasks/7/events?after=10&limit=50'],
    ['GET', 'presets'],
    ['GET', 'presets/8'],
    ['POST', 'presets', { ...content, connection_id: 4 }],
    ['PUT', 'presets/8', { name: 'y', version: 2, input: {}, connection_id: 4 }],
    ['DELETE', 'presets/8?version=3'],
  ])
})
it('连接修改保留采集开关和版本，候选凭据测试和选定按指定侧提交', async () => {
  const { api, sent } = requests()
  const fields = {
    name: '库',
    config: {},
    environment: 'test' as const,
    secrets: {},
    metrics_enabled: true,
  }
  const draft = { plugin: 'db', ...fields }
  const confirm = { name: '库', preview_task: 9 }
  await api.connections()
  await api.connection(4)
  await api.createConnection(draft)
  await api.testDraft(draft, 4)
  await api.updateConnection(4, 3, draft)
  await api.metrics(4, 24, new AbortController().signal)
  await api.rotate(4, { value: 'sample' }, {}, confirm)
  await api.testConnection(4, 'staged')
  await api.resolveRotation(4, 'staged', 5)
  await api.deleteConnection(4, 6)
  expect(sent).toEqual([
    ['GET', 'connections'],
    ['GET', 'connections/4'],
    ['POST', 'connections', draft],
    ['POST', 'connections/test', { ...draft, id: 4 }],
    ['PUT', 'connections/4', { ...fields, version: 3 }],
    ['GET', 'connections/4/metrics?hours=24'],
    ['POST', 'connections/4/rotate', { secrets: { value: 'sample' }, input: {}, confirm }],
    ['POST', 'connections/4/test?use=staged'],
    ['POST', 'connections/4/resolve', { use: 'staged', version: 5 }],
    ['DELETE', 'connections/4?version=6'],
  ])
})
it('下载预检失败时返回服务提示且不触发浏览器下载', async () => {
  const createElement = vi.fn()
  vi.stubGlobal('document', { createElement })
  const send = vi.fn(async () =>
    Response.json({ error: { code: 'missing', message: '文件不存在' } }, { status: 404 }),
  )
  await expect(
    createTransport(send).download(3, 0, new AbortController().signal),
  ).rejects.toMatchObject({ code: 'missing', message: '文件不存在' })
  expect(send).toHaveBeenCalledWith(
    'backups/3/files/0',
    expect.objectContaining({ method: 'HEAD' }),
  )
  expect(createElement).not.toHaveBeenCalled()
})
