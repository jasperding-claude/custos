import { onActivated, onBeforeUnmount, onDeactivated, ref, shallowRef, watch, type Ref } from 'vue'
import type { History, Saved, Series } from './api'
import { useSession } from './session'
import { useTab } from './workspace'

const format = new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 2 })
export const number = (value?: number | null) =>
  value == null ? '不可用' : format.format(Number(value))

// 保留真实的时间间距，断点两侧分别起笔。单点也要可见。
export function segments(series: Series, now: number, hours: number, mini: boolean) {
  const values = series.points.flatMap(([, v]) => (v == null ? [] : [Number(v)]))
  const low = mini && values.length ? Math.min(...values) : Math.min(0, ...values)
  const peak = Math.max(...values)
  const high = peak > low ? peak : low + Math.max(1, Math.abs(low))
  const span = hours * 3600000
  const points = series.points.map(([t, v, broken], i) => ({
    t,
    v,
    x: 1 + 398 * (1 - (now - t) / span),
    y: 96 - (92 * (Number(v) - low)) / (high - low),
    start: broken || series.points[i - 1]?.[1] == null,
  }))
  const path = points
    .map((p) => (p.v == null ? '' : (p.start ? 'M' : 'L') + p.x + ' ' + p.y))
    .join(' ')
  const dots = points.filter(
    (p, i) =>
      p.v != null &&
      (i === points.length - 1 || (p.start && (points[i + 1]?.start || points[i + 1]?.v == null))),
  )
  return { points, high, low, path, dots, empty: !values.length }
}

export function useHistory(targets: Ref<Saved[]>, hours: () => number, paused = () => false) {
  const api = useSession().api,
    tab = useTab()
  const active = ref(true),
    visible = ref(!document.hidden)
  const data = shallowRef<Record<number, History>>({}),
    errors = ref<Record<number, boolean>>({})
  function visibility() {
    visible.value = !document.hidden
  }
  document.addEventListener('visibilitychange', visibility)
  onActivated(() => (active.value = true))
  onDeactivated(() => (active.value = false))
  onBeforeUnmount(() => document.removeEventListener('visibilitychange', visibility))
  watch(
    [
      () =>
        targets.value
          .map((c) => [c.id, c.version, c.metrics_enabled, c.rotation_task].join('/'))
          .join(','),
      hours,
      () => active.value && visible.value && !tab.background,
      () => tab.refresh,
      paused,
    ],
    ([ids, range, shown], old, cleanup) => {
      if (ids !== old[0] || range !== old[1]) {
        data.value = {}
        errors.value = {}
      }
      if (!shown) return
      const controller = new AbortController()
      let timer: ReturnType<typeof setTimeout>
      cleanup(() => {
        controller.abort()
        clearTimeout(timer)
      })
      async function load() {
        const next = { ...data.value }
        await Promise.all(
          targets.value.map(async (c) => {
            if (c.metrics_enabled === false || c.rotation_task) return
            try {
              next[c.id] = await api.metrics(c.id, Number(range), controller.signal)
              if (!controller.signal.aborted) errors.value[c.id] = false
            } catch {
              if (!controller.signal.aborted) errors.value[c.id] = true
            }
          }),
        )
        if (controller.signal.aborted) return
        data.value = next
        const waiting = targets.value.some((c) => {
          const h = next[c.id]
          return h && (h.waiting_unlock || h.auth_failed || !h.series.length)
        })
        if (!paused() && targets.value.length) timer = setTimeout(load, waiting ? 5000 : 30000)
      }
      void load()
    },
    { immediate: true },
  )
  return { data, errors }
}
