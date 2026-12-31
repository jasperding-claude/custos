<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue'

import { capable } from './backups'
import { environments, marker } from './connections'
import { useWorkspace } from './workspace'
const props = defineProps<{ path: string; owner?: number }>()
const emit = defineEmits<{ navigate: [url: string] }>()
const workspace = useWorkspace()
const expanded = ref(new Set<string>()),
  focus = ref('/'),
  tree = ref<HTMLElement>()
interface Item {
  key: string
  name: string
  level: number
  path?: string
  group?: boolean
  parent?: string
  note?: string
  children?: boolean
  status?: ReturnType<typeof marker>
  production?: boolean
}
watch(
  () => props.owner,
  (id) => {
    if (id) expanded.value.add('/connections/' + id)
  },
  { immediate: true },
)
function hasChildren(plugin: string) {
  return (
    !!workspace.plugin(plugin)?.views?.length ||
    workspace.actions.some((x) => x.p.id === plugin && x.a.connection)
  )
}
const items = computed(() => {
  const out: Item[] = []
  function link(path: string, name: string, parent?: string) {
    out.push({ path, key: path, name, level: parent ? 2 : 1, parent })
  }
  function group(key: string, name: string, production = false) {
    out.push({ key, name, group: true, level: 1, production })
    return !expanded.value.has(key)
  }
  link('/', '总览')
  for (const [env, name] of Object.entries(environments)) {
    const rows = workspace.connections?.filter((c) => c.environment === env)
    if (!rows?.length || !group(env, name, env === 'production')) continue
    for (const c of rows) {
      const path = '/connections/' + c.id,
        host = String(c.config.host ?? '')
      out.push({
        path,
        key: path,
        name: c.name,
        level: 2,
        parent: env,
        children: hasChildren(c.plugin),
        status: marker(c),
        note: c.rotation_task
          ? marker(c).label
          : /^\d+\.\d+\.\d+\.\d+$/.test(host)
            ? host.split('.').slice(-2).join('.')
            : host,
      })
      if (!expanded.value.has(path)) continue
      const views = workspace.plugin(c.plugin)?.views ?? []
      for (const v of views) {
        const url = '/views/' + c.plugin + '/' + v.id + '/' + c.id
        out.push({ key: url, path: url, name: v.title, level: 3, parent: path })
      }
      if (capable(workspace.plugin(c.plugin))) {
        const url = '/backups/' + c.id
        out.push({ key: url, path: url, name: '备份与计划', level: 3, parent: path })
      }
      const more = workspace.actions.filter(
        ({ p, a }) => p.id === c.plugin && a.connection && !views.some((v) => v.action === a.id),
      )
      const parent = views.length ? path + '/more' : path
      if (views.length && more.length) {
        out.push({ key: parent, name: '更多操作', level: 3, parent: path, children: true })
        if (!expanded.value.has(parent)) continue
      }
      for (const { a, path: base } of more) {
        const url = base + '?connection=' + c.id
        out.push({ key: url, path: url, name: a.title, level: views.length ? 4 : 3, parent })
      }
    }
  }
  if (workspace.graphs.length && group('graphs', '网络图'))
    for (const p of workspace.graphs)
      link('/action/' + p.plugin + '/' + p.action + '?preset=' + p.id, p.name, 'graphs')
  const plugins = new Set(workspace.actions.filter((x) => !x.a.connection).map((x) => x.p))
  for (const p of [...plugins].sort(
    (a, b) => Number(b.id === 'custos.netdiag') - Number(a.id === 'custos.netdiag'),
  ))
    if (group(p.id, p.name))
      for (const x of workspace.actions)
        if (x.p === p && !x.a.connection) link(x.path, x.a.title, p.id)
  link('/connections', '全部连接')
  link('/tasks', '任务记录')
  link('/audit', '审计')
  return out
})
const current = computed(
  () =>
    items.value.find((x) => x.path === props.path) ??
    items.value.find((x) => x.key === '/connections/' + props.owner) ??
    items.value.find((x) => x.key === '/tasks' && props.path.startsWith('/tasks/')),
)
const branch = (x: Item) => x.group || !!x.children
const open = (x: Item) => (x.group ? !expanded.value.has(x.key) : expanded.value.has(x.key))
function toggle(x: Item) {
  if (!expanded.value.delete(x.key)) expanded.value.add(x.key)
}
function activate(x: Item) {
  focus.value = x.key
  if (x.group || (x.children && (!x.path || !open(x)))) toggle(x)
  if (x.path) {
    emit('navigate', x.path)
  }
}
function move(index: number) {
  const x = items.value[index]
  if (!x) return
  focus.value = x.key
  void nextTick(() => tree.value?.querySelectorAll<HTMLButtonElement>('button')[index]?.focus())
}
function key(e: KeyboardEvent, x: Item, i: number) {
  if (e.isComposing) return
  switch (e.key) {
    case 'ArrowDown':
      move(i + 1)
      break
    case 'ArrowUp':
      move(i - 1)
      break
    case 'Home':
      move(0)
      break
    case 'End':
      move(items.value.length - 1)
      break
    case 'ArrowRight':
      if (branch(x)) {
        if (!open(x)) toggle(x)
        else if (items.value[i + 1]?.parent === x.key) move(i + 1)
      }
      break
    case 'ArrowLeft':
      if (branch(x) && open(x)) toggle(x)
      else move(items.value.findIndex((y) => y.key === x.parent))
      break
    default:
      return
  }
  e.preventDefault()
}
watch(items, (list) => {
  if (!list.some((x) => x.key === focus.value)) focus.value = current.value?.key ?? '/'
})
defineExpose({
  focus: () => move(items.value.findIndex((x) => x.key === (current.value?.key ?? focus.value))),
})
</script>
<template>
  <nav ref="tree" role="tree" aria-label="导航树">
    <button
      v-for="(x, i) in items"
      :key="x.key"
      role="treeitem"
      :aria-level="x.level"
      :aria-expanded="branch(x) ? open(x) : undefined"
      :aria-selected="current === x"
      :tabindex="focus === x.key ? 0 : -1"
      :class="{ group: x.group, error: x.production }"
      :title="x.name"
      @focus="focus = x.key"
      @keydown="key($event, x, i)"
      @click="activate(x)"
    >
      <span v-if="x.production" aria-hidden="true">■</span>
      <span v-else-if="x.path === '/'" aria-hidden="true">⌂</span>
      <span v-else-if="branch(x)" class="arrow" aria-hidden="true" @click.stop="toggle(x)">{{
        open(x) ? '⌄' : '›'
      }}</span>

      <span v-if="x.status" :class="x.status.tone" role="img" :aria-label="x.status.label">{{
        x.status.icon
      }}</span>
      <span class="truncate">{{ x.name }}</span><small v-if="x.note">{{ x.note }}</small>
    </button>
  </nav>
</template>
