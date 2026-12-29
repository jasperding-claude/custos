import { afterEach, expect, it, vi } from 'vitest'
import { createTransport, http, parser } from './http'
import { ApiError } from './api'
const encode = (s: string) => new TextEncoder().encode(s)
it('逐字节切开 UTF-8、CRLF、心跳和多行数据', () => {
  const emit = vi.fn(),
    push = parser(emit)
  for (const b of encode(
    ': alive\r\n\r\nid: 7\r\ndata: 中文\r\ndata:  第二行\r\n\r\ndata: 半条',
  ))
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
const ahead = () =>
  Response.json({ error: { code: 'event_cursor_ahead' } }, { status: 409 })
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
  expect(observer.status).toHaveBeenLastCalledWith(
    expect.stringContaining('令牌无效'),
  )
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
