import {
  ApiError,
  decode,
  type Entry,
  type Observer,
  type Transport,
} from './api'
import { stringify } from 'lossless-json'
/** 与 fetch 语义相同，path 不含 /api/ 前缀。桌面端由 Rust 侧转发。 */
export type Fetcher = (path: string, init?: RequestInit) => Promise<Response>
async function checked(send: Fetcher, path: string, init?: RequestInit) {
  try {
    const response = await send(path, init)
    if (response.ok) return response
    const detail = (await response.json().catch(() => null))?.error
    throw new ApiError(
      response.status,
      detail?.code ?? 'request_failed',
      detail?.message ?? '服务请求失败',
      detail?.path,
      detail?.rule,
      detail ?? {},
    )
  } catch (e) {
    if (e instanceof ApiError) throw e
    throw new ApiError(0, 'offline', '无法连接服务')
  }
}
async function request<T>(
  send: Fetcher,
  path: string,
  init?: RequestInit,
): Promise<T> {
  const response = await checked(send, path, init)
  try {
    const raw = await response.text()
    return (raw ? decode(raw) : undefined) as T
  } catch {
    throw new ApiError(response.status, 'invalid_response', '服务响应不完整')
  }
}

export function parser(dispatch: (id: string, data: string) => void) {
  const decoder = new TextDecoder()
  let line = '',
    id = '',
    cr = false
  let data: string[] = []
  return (chunk: Uint8Array) => {
    for (const c of decoder.decode(chunk, { stream: true })) {
      if (cr && c === '\n') {
        cr = false
        continue
      }
      cr = c === '\r'
      if (!cr && c !== '\n') {
        line += c
        continue
      }
      if (!line) {
        if (data.length) dispatch(id, data.join('\n'))
        data = []
        id = ''
      } else {
        const i = line.indexOf(':')
        const key = i < 0 ? line : line.slice(0, i)
        const value = i < 0 ? '' : line.slice(i + 1).replace(/^ /, '')
        if (key === 'data') data.push(value)
        if (key === 'id') id = value
      }
      line = ''
    }
  }
}
function subscribe(send: Fetcher, observer: Observer) {
  let cursor: string | undefined,
    stopped = false,
    resetting = false,
    delay = 1000
  let active: AbortController | undefined,
    retry: ReturnType<typeof setTimeout> | undefined
  async function connect() {
    if (stopped || active) return
    const controller = (active = new AbortController())
    let watchdog: ReturnType<typeof setTimeout>
    function heartbeat() {
      clearTimeout(watchdog)
      watchdog = setTimeout(() => controller.abort(), 40000)
    }
    heartbeat()
    const push = parser((id, data) => {
      if (id && cursor && BigInt(id) <= BigInt(cursor)) return
      observer.event(decode(data) as Entry)
      if (id) {
        cursor = id
        resetting = false
      }
    })
    try {
      const response = await checked(send, 'events', {
        signal: controller.signal,
        headers: cursor ? { 'Last-Event-ID': cursor } : {},
      })
      if (stopped || !response.body) return
      observer.status('已连接')
      const reader = response.body.getReader()
      while (!stopped) {
        const { value, done } = await reader.read()
        if (done) break
        heartbeat()
        push(value)
        delay = 1000
      }
    } catch (e) {
      if (stopped) return
      if (e instanceof ApiError) {
        if (e.status === 401) {
          stopped = true
          observer.status('令牌无效，请重启服务并刷新')
        }
        if (e.status === 409 && e.code === 'event_cursor_ahead') {
          if (resetting) {
            stopped = true
            observer.status('游标异常，请刷新')
          } else {
            resetting = true
            cursor = '0'
            observer.reset()
          }
        }
      }
    } finally {
      clearTimeout(watchdog!)
      controller.abort()
      active = undefined
      if (!stopped) {
        observer.status('正在重连')
        retry = setTimeout(connect, delay)
        delay = Math.min(30000, delay * 2)
      }
    }
  }
  function resume() {
    if (document.visibilityState === 'visible') {
      if (active) active.abort()
      else {
        clearTimeout(retry)
        void connect()
      }
    }
  }
  globalThis.document?.addEventListener('visibilitychange', resume)
  void connect()
  return () => {
    stopped = true
    clearTimeout(retry)
    active?.abort()
    globalThis.document?.removeEventListener('visibilitychange', resume)
  }
}
function query(values: Record<string, string | number | undefined>) {
  const parts = Object.entries(values)
    .filter(([, v]) => v !== undefined && v !== '')
    .map(([k, v]) => k + '=' + encodeURIComponent(v!))
  return parts.length ? '?' + parts.join('&') : ''
}
export function createTransport(send: Fetcher): Transport {
  const json = (method: string, body: unknown) => ({
    method,
    headers: { 'Content-Type': 'application/json' },
    body: stringify(body),
  })
  return {
    view: (plugin, view, connection_id, input, signal) =>
      request(send, 'views/' + plugin + '/' + view, {
        ...json('POST', { connection_id, input }),
        signal,
      }),
    plugins: () => request(send, 'plugins'),
    tasks: (before, connection_id) =>
      request(send, 'tasks' + query({ before, connection_id })),
    task: (id) => request(send, 'tasks/' + id),
    create: (plugin, action, input, connection_id, confirm) =>
      request(
        send,
        'tasks',
        json('POST', { plugin, action, input, connection_id, confirm }),
      ),
    cancel: (id) =>
      request(send, 'tasks/' + id + '/cancel', { method: 'POST' }),
    history: (id, after, limit) =>
      request(
        send,
        'tasks/' + id + '/events?after=' + after + '&limit=' + limit,
      ),
    presets: () => request(send, 'presets'),
    preset: (id) => request(send, 'presets/' + id),
    createPreset: (content, connection_id) =>
      request(send, 'presets', json('POST', { ...content, connection_id })),
    updatePreset: (id, version, name, input, connection_id) =>
      request(
        send,
        'presets/' + id,
        json('PUT', { version, name, input, connection_id }),
      ),
    deletePreset: (id, version) =>
      request(send, 'presets/' + id + '?version=' + version, {
        method: 'DELETE',
      }),
    connections: () => request(send, 'connections'),
    connection: (id) => request(send, 'connections/' + id),
    createConnection: (draft) =>
      request(send, 'connections', json('POST', draft)),
    updateConnection: (id, version, { environment, name, config, secrets }) =>
      request(
        send,
        'connections/' + id,
        json('PUT', { version, environment, name, config, secrets }),
      ),
    deleteConnection: (id, version) =>
      request(send, 'connections/' + id + '?version=' + version, {
        method: 'DELETE',
      }),
    testConnection: (id) =>
      request(send, 'connections/' + id + '/test', { method: 'POST' }),
    testDraft: (draft, id) =>
      request(send, 'connections/test', json('POST', { ...draft, id })),
    audit: (filter) => request(send, 'audit' + query({ ...filter })),
    subscribe: (observer) => subscribe(send, observer),
  }
}
export const http = createTransport((path, init) => fetch('/api/' + path, init))
