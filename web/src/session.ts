import { defineStore } from 'pinia'
import { inject, ref, shallowRef, type InjectionKey } from 'vue'
import type {
  Catalog,
  Connection,
  Entry,
  Observer,
  Task,
  Transport,
} from './api'
export const transport: InjectionKey<Transport> = Symbol()
export const labels: Record<string, string> = {
  queued: '排队中',
  running: '执行中',
  failed: '失败',
  cancelled: '已取消',
  interrupted: '已中断',
  succeeded: '成功',
}
export const useSession = defineStore('session', () => {
  const api = inject(transport)!
  const catalog = shallowRef<Catalog>(),
    repeat = shallowRef<Pick<Task, 'plugin' | 'action' | 'input' | 'connection_id'>>()
  const status = ref<Connection>('连接中'),
    epoch = ref(0),
    reset = ref(0),
    error = ref('')
  const listeners = new Set<Observer['event']>()
  let version = 0
  async function refresh() {
    const id = ++version
    try {
      const data = await api.plugins()
      if (version === id) {
        catalog.value = data
        error.value = ''
      }
    } catch (e) {
      if (version === id) error.value = String(e)
    }
  }
  function start() {
    void refresh()
    return api.subscribe({
      event: (e) => listeners.forEach((fn) => fn(e)),
      reset() {
        reset.value++
        catalog.value = undefined
        repeat.value = undefined
        void refresh()
      },
      status(s) {
        status.value = s
        if (s === '已连接') {
          epoch.value++
          if (epoch.value > 1 || error.value) void refresh()
        }
      },
    })
  }
  function listen(fn: (e: Entry) => void) {
    listeners.add(fn)
    return () => listeners.delete(fn)
  }
  /** 等待任务结束。alive 返回 false 后放弃等待，返回 undefined。 */
  async function settled(id: number, alive: () => boolean) {
    let changed = false
    let wake: (() => void) | undefined
    const stop = listen((e) => {
      if (e.task_id !== id || e.kind !== 'state') return
      changed = true
      wake?.()
    })
    try {
      while (alive()) {
        changed = false
        const task = await api.task(id)
        if (task.ended_at) return alive() ? task : undefined
        // 事件流可能正在重连，因此仍定时查询。
        if (!changed)
          await new Promise<void>((resolve) => {
            wake = resolve
            setTimeout(resolve, 2000)
          })
      }
    } finally {
      stop()
    }
  }
  return {
    settled,
    api,
    catalog,
    repeat,
    status,
    epoch,
    reset,
    error,
    start,
    listen,
    refresh,
  }
})
