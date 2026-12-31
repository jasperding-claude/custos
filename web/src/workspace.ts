import {
  computed,
  inject,
  onBeforeUnmount,
  onUnmounted,
  reactive,
  ref,
  shallowRef,
  watch,
  type InjectionKey,
} from 'vue'
import { defineStore } from 'pinia'
import { useRouter, useRoute } from 'vue-router'
import { useSession } from './session'
import type { PresetSummary, Saved, Summary, Schedule } from './api'
import { visible } from './connections'
import { isTopology } from './schema'

export const desktop = '__TAURI_INTERNALS__' in window
export const mac = /Mac/.test(navigator.platform)
export const overlay = desktop && mac
export function read(key: string) {
  try {
    return localStorage.getItem(key)
  } catch {
    return null
  }
}
export function write(key: string, value: string) {
  try {
    localStorage.setItem(key, value)
  } catch {
    /* 禁用存储时仅保留本次状态。 */
  }
}
export function theme(value: string | null) {
  return value === 'system' || value === 'light' ? value : 'dark'
}

export const useWorkspace = defineStore('workspace', () => {
  const session = useSession()
  const connections = shallowRef<Saved[]>(),
    presets = shallowRef<PresetSummary[]>(),
    tasks = shallowRef<Summary[]>([])
  const nextSchedule = shallowRef<Pick<Schedule, 'name' | 'next_at' | 'zone'>>()
  const counts = shallowRef<{ running: number; queued: number }>()
  const problems = reactive({ connections: '', presets: '', tasks: '' })
  let revision = 0,
    batch = 0
  async function loadConnections() {
    const n = ++revision
    try {
      const data = await session.api.connections()
      if (n === revision) {
        connections.value = data.items.slice()
        problems.connections = ''
      }
    } catch (e) {
      if (n === revision) problems.connections = String(e)
    }
  }
  let presetsRevision = 0
  async function loadPresets() {
    const n = ++presetsRevision
    try {
      const data = await session.api.presets()
      if (n === presetsRevision) {
        presets.value = data.items
        problems.presets = ''
      }
    } catch (e) {
      if (n === presetsRevision) problems.presets = String(e)
    }
  }
  async function loadTasks() {
    const n = ++batch
    try {
      const page = await session.api.tasks()
      if (n !== batch) return
      tasks.value = page.items
      if (page.running != null && page.queued != null)
        counts.value = { running: page.running, queued: page.queued }
      problems.tasks = ''
    } catch (e) {
      if (n === batch) problems.tasks = String(e)
    }
  }
  function start() {
    function refresh() {
      void loadConnections()
      void loadPresets()
      void loadTasks()
    }
    watch(() => [session.epoch, session.reset], refresh, { immediate: true })
    let timer: ReturnType<typeof setTimeout> | undefined
    const stop = session.listen((e) => {
      if (e.kind === 'state' && !timer)
        timer = setTimeout(() => {
          timer = undefined
          void loadTasks()
          void loadConnections()
        }, 180)
    })
    onUnmounted(() => {
      stop()
      clearTimeout(timer)
    })
  }
  const plugin = (id: string) => session.catalog?.plugins.find((p) => p.id === id)
  const connection = (id?: number) => connections.value?.find((c) => c.id === id)
  const title = (p: string, id: string) => plugin(p)?.actions.find((a) => a.id === id)?.title ?? id
  const graphs = computed(
    () =>
      presets.value?.filter((p) => {
        const action = plugin(p.plugin)?.actions.find((a) => a.id === p.action)
        return Object.values(action?.input_schema?.properties ?? {}).some(isTopology)
      }) ?? [],
  )
  const actions = computed(
    () =>
      session.catalog?.plugins.flatMap((p) =>
        visible(p).map((a) => ({ p, a, path: '/action/' + p.id + '/' + a.id })),
      ) ?? [],
  )
  return {
    connections,
    connection,
    presets,
    tasks,
    counts,
    nextSchedule,
    problems,
    loadConnections,
    loadPresets,
    loadTasks,
    start,
    plugin,
    title,
    graphs,
    actions,
  }
})

export interface Tab {
  path: string
  cachedResult?: boolean
  background?: boolean
  refresh?: number
  auto?: boolean
  scroll?: number
  graph?: { text: string; only: string; node?: number; list: boolean }
  selected?: Record<string, number>
  connection?: number
  before?: number
  audit?: { event: string; action: string; from: string; to: string; connection?: number }
  backupFilter?: string
  progress?: string
  output?: number
}
export const tabKey: InjectionKey<Tab> = Symbol()
export function useTab() {
  return inject(tabKey, () => reactive<Tab>({ path: '/' }), true)
}
const key = 'custos.tabs'
const allowed =
  /^\/(?:backups(?:\/\d+)?|connections(?:\/\d+)?|tasks(?:\/\d+)?|audit|views\/[a-z][a-z0-9._-]*\/[a-z][a-z0-9._-]*\/\d+|action\/[a-z][a-z0-9._-]*\/[a-z][a-z0-9._-]*(?:\?(?:connection|preset)=\d+)?)?$/
function restore(): Tab[] {
  try {
    const tabs: Tab[] = JSON.parse(read(key) ?? '[]')
    return tabs
      .filter((t) => typeof t.path === 'string' && allowed.test(t.path))
      .map((t) => ({ ...t, auto: false, background: false, cachedResult: false }))
  } catch {
    return []
  }
}
export function lastTab() {
  const path = read('custos.current')
  return path && restore().some((t) => t.path === path) ? path : '/'
}
export const isForm = (path: string) => /^\/connections\/(new|\d+\/edit)$/.test(path)
export function useTabs() {
  const router = useRouter(),
    route = useRoute(),
    workspace = useWorkspace()
  const initial = restore()
  const detail = (t: Tab) => t.path.startsWith('/tasks/')
  const last = initial.find((t) => detail(t) && t.path === route.path) ?? initial.find(detail)
  const tabs = ref<Tab[]>(initial.filter((t) => !detail(t) || t === last))
  const session = useSession()
  let fromTree = ''
  function navigate(url: string) {
    fromTree = url
    void router.push(url).finally(() => {
      fromTree = ''
    })
  }
  const form = computed(() => isForm(route.path))
  const path = ref(tabs.value[0]?.path ?? '/')
  const active = computed(() => tabs.value.find((t) => t.path === path.value)!)
  const revision = ref(0)
  // 已绑定连接的动作切换目标时同步更新地址，保留正在填写的表单。
  watch(
    () => active.value?.connection,
    (id) => {
      const current = active.value
      if (
        !current ||
        !id ||
        form.value ||
        !route.query.connection ||
        !route.params.action ||
        Number(route.query.connection) === id
      )
        return
      const next = route.path + '?connection=' + id
      const other = tabs.value.find((t) => t.path === next)
      if (other) tabs.value.splice(tabs.value.indexOf(other), 1)
      current.path = next
      path.value = next
      void router.replace(next)
    },
  )
  watch(active, (next, old) => {
    if (old) old.background = true
    if (next) next.background = false
    revision.value++
  })
  watch(
    () => route.fullPath,
    () => {
      if (!form.value) {
        const id = Number(route.query.connection),
          preset = Number(route.query.preset)
        path.value =
          route.path +
          (route.path.startsWith('/action/')
            ? Number.isSafeInteger(preset) && preset > 0
              ? '?preset=' + preset
              : Number.isSafeInteger(id) && id > 0
                ? '?connection=' + id
                : ''
            : '')
      }
      if (allowed.test(path.value)) write('custos.current', path.value)
      if (!active.value) {
        const next = { path: path.value, auto: fromTree === path.value }
        const index = detail(next) ? tabs.value.findIndex(detail) : -1
        if (index >= 0) tabs.value.splice(index, 1, next)
        else tabs.value.push(next)
      } else if (session.repeat && path.value.startsWith('/action/')) {
        active.value.output = undefined
      }
    },
    { immediate: true },
  )
  // 只序列化明确列出的界面字段，不写入动作、预览、日志或连接表单。
  function persist() {
    write(
      key,
      JSON.stringify(
        tabs.value
          .filter((t) => allowed.test(t.path))
          .map(
            ({
              path,
              scroll,
              graph,
              selected,
              connection,
              before,
              audit,
              backupFilter,
              output,
            }) => ({
              path,
              scroll,
              graph,
              selected,
              connection,
              before,
              audit,
              backupFilter,
              output,
            }),
          ),
      ),
    )
  }
  watch(tabs, persist, { deep: true, immediate: true })
  onBeforeUnmount(persist)
  function owner(t: Tab) {
    const r = router.resolve(t.path)
    if (r.path.startsWith('/backups')) return Number(r.params.id) || undefined
    if (r.params.view || r.path.startsWith('/connections/')) return Number(r.params.id)
    if (r.path.startsWith('/tasks/'))
      return (
        t.connection ??
        workspace.tasks.find((x) => x.id === Number(r.params.id))?.connection_id ??
        undefined
      )
    return t.connection ?? (Number(r.query.connection) || undefined)
  }
  function label(t: Tab) {
    const r = router.resolve(t.path),
      c = workspace.connection(owner(t))
    if (r.path.startsWith('/backups')) return (c ? c.name + ' · ' : '') + '备份与计划'
    if (r.params.view) {
      const spec = workspace
        .plugin(String(r.params.plugin))
        ?.views?.find((v) => v.id === r.params.view)
      return (c?.name ?? '#' + r.params.id) + ' · ' + (spec?.title ?? r.params.view)
    }
    if (r.params.plugin) {
      const preset = Number(r.query.preset)
      if (preset)
        return workspace.presets?.find((p) => p.id === preset)?.name ?? '网络图 #' + preset
      return (
        (c ? c.name + ' · ' : '') +
        workspace.title(String(r.params.plugin), String(r.params.action))
      )
    }
    if (r.path.startsWith('/connections/')) return c?.name ?? '连接 #' + r.params.id
    if (r.params.id) return '任务详情'
    return (
      (
        { '/': '总览', '/connections': '连接', '/tasks': '任务记录', '/audit': '审计' } as Record<
          string,
          string
        >
      )[r.path] ?? '总览'
    )
  }
  async function close(t: Tab) {
    const i = tabs.value.indexOf(t)
    if (i < 0) return
    if (t === active.value) {
      const next = tabs.value[i + 1] ?? tabs.value[i - 1]
      if (!next && path.value === '/') return
      await router.replace(next?.path ?? '/')
    }
    tabs.value.splice(i, 1)
  }
  return { tabs, form, path, active, owner, label, close, revision, navigate }
}

const preference = globalThis.matchMedia?.('(prefers-color-scheme: light)')
export function applyTheme(mode: string) {
  document.documentElement.dataset.theme =
    mode === 'system' ? (preference?.matches ? 'light' : 'dark') : mode
}
preference?.addEventListener?.('change', () => applyTheme(theme(read('custos.theme'))))
