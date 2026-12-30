import { Channel, invoke } from '@tauri-apps/api/core'
import { createTransport, type Fetcher } from './http'

export interface Status {
  running: boolean
  version: string | null
  expected: string
}
export interface Failure {
  code: string
  message: string
  log?: string
}
export const service = {
  start: () => invoke<Status>('service_start'),
  status: () => invoke<Status>('service_status'),
  stop: (confirmed: boolean) => invoke<Status>('service_stop', { confirmed }),
  restart: (confirmed: boolean) =>
    invoke<Status>('service_restart', { confirmed }),
}
export function failure(e: unknown): Failure {
  return typeof e === 'object' && e !== null && 'message' in e
    ? (e as Failure)
    : { code: 'internal', message: String(e) }
}

interface Opened {
  status: number
  body: string
  id: number | null
}
// 把 Rust 侧转发的数据块还原为标准的流式响应，重连、续传和去重沿用浏览器端的实现。
async function events(init?: RequestInit) {
  const signal = init?.signal
  let id: number | null = null,
    done = false
  let output!: ReadableStreamDefaultController<Uint8Array>
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      output = controller
    },
    cancel: close,
  })
  function close() {
    done = true
    if (id !== null) void invoke('close_events', { id })
    id = null
  }
  const channel = new Channel<ArrayBuffer>()
  channel.onmessage = (chunk) => {
    if (done) return
    if (chunk.byteLength) return output.enqueue(new Uint8Array(chunk))
    done = true
    id = null
    output.close()
  }
  const last = new Headers(init?.headers).get('Last-Event-ID')
  const opened = await invoke<Opened>('open_events', { last, channel })
  if (opened.status !== 200)
    return new Response(opened.body, { status: opened.status })
  if (!done) id = opened.id
  function abort() {
    if (done) return
    close()
    output.error(new DOMException('Aborted', 'AbortError'))
  }
  if (signal?.aborted) abort()
  else signal?.addEventListener('abort', abort, { once: true })
  return new Response(body)
}
export const send: Fetcher = async (path, init) => {
  if (path === 'events') return events(init)
  const signal = init?.signal
  signal?.throwIfAborted()
  const cancellation = signal ? new Channel<number>() : undefined
  let id: number | undefined
  function abort() {
    if (id !== undefined) void invoke('close_events', { id })
  }
  if (cancellation)
    cancellation.onmessage = (value) => {
      id = value
      if (signal?.aborted) abort()
    }
  signal?.addEventListener('abort', abort, { once: true })
  const reply = await invoke<{ status: number; body: string }>(
    cancellation ? 'cancellable_api' : 'api',
    {
      ...(cancellation && { cancellation }),
      method: init?.method ?? 'GET',
      path,
      body: init?.body ?? null,
    },
  ).finally(() => signal?.removeEventListener('abort', abort))
  return new Response(reply.body || null, { status: reply.status })
}
export const transport = createTransport(send)
transport.download = async (id, index, signal) => {
  signal.throwIfAborted()
  const cancellation = new Channel<number>()
  let key: number | undefined
  function cancel() {
    if (key !== undefined) void invoke('close_events', { id: key })
  }
  cancellation.onmessage = (value) => {
    key = value
    if (signal.aborted) cancel()
  }
  signal.addEventListener('abort', cancel, { once: true })
  try {
    await invoke('download_backup', { id, index, offset: -new Date().getTimezoneOffset(), cancellation })
    return '文件已保存，SHA-256 校验通过'
  } catch (e) {
    throw new Error(failure(e).message)
  } finally {
    signal.removeEventListener('abort', cancel)
  }
}
