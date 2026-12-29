import {
  ApiError,
  decode,
  type Entry,
  type Observer,
  type Transport,
} from './api'
import { stringify } from 'lossless-json'
async function checked(path: string, init?: RequestInit) {
  try {
    const response = await fetch('/api/' + path, init)
    if (response.ok) return response
    const detail = (await response.json().catch(() => null))?.error
    throw new ApiError(
      response.status,
      detail?.code ?? 'request_failed',
      detail?.message ?? '服务请求失败',
      detail?.path,
      detail?.rule,
    )
  } catch (e) {
    if (e instanceof ApiError) throw e
    throw new ApiError(0, 'offline', '无法连接服务')
  }
}
async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await checked(path, init)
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
export function subscribe(observer: Observer) {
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
      const response = await checked('events', {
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
export const http: Transport = {
  plugins: () => request('plugins'),
  tasks: (before) => request('tasks' + (before ? '?before=' + before : '')),
  task: (id) => request('tasks/' + id),
  create: (plugin, action, input) =>
    request('tasks', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: stringify({ plugin, action, input }),
    }),
  cancel: (id) => request('tasks/' + id + '/cancel', { method: 'POST' }),
  history: (id, after, limit) =>
    request('tasks/' + id + '/events?after=' + after + '&limit=' + limit),
  subscribe,
}
