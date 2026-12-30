<script setup lang="ts">
import { computed, nextTick, onUnmounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { useSession } from './session'
import { address } from './connections'
import { applyTheme, mac, overlay, read, theme, write, useTabs, useWorkspace } from './workspace'
import Home from './Home.vue'
import type { Tab } from './workspace'
import Tree from './Tree.vue'
import Finder from './Finder.vue'
import Tabs from './Tabs.vue'
import ViewPane from './ViewPane.vue'
import ConnectionForm from './ConnectionForm.vue'
import StatusBar from './StatusBar.vue'
const session = useSession(),
  workspace = useWorkspace(),
  route = useRoute(),
  router = useRouter()
onUnmounted(session.start())
workspace.start()
const { tabs, path, active, owner, label, form, close, revision, navigate } = useTabs()
const selected = computed(() => workspace.connection(owner(active.value)))
const location = computed(() => {
  const r = router.resolve(path.value)
  return { ...r, name: r.name ?? undefined }
})
const finder = ref<InstanceType<typeof Finder>>(),
  tree = ref<InstanceType<typeof Tree>>(),
  menu = ref<HTMLButtonElement>()
const open = ref(false),
  mode = ref(theme(read('custos.theme')))
watch(mode, (m) => {
  applyTheme(m)
  write('custos.theme', m)
})
const narrow = globalThis.matchMedia?.('(max-width:899px)')
function resetMenu() {
  open.value = false
}
narrow?.addEventListener?.('change', resetMenu)
onUnmounted(() => narrow?.removeEventListener?.('change', resetMenu))
function hide() {
  open.value = false
  menu.value?.focus()
}
function toggle() {
  if (open.value) return hide()
  open.value = true
  void nextTick(() => tree.value?.focus())
}
// 每个打开的动作独立缓存，关闭标签即销毁。连接变更时路径改变，缓存键不变。
const keys = new WeakMap<Tab, symbol>()
function cacheKey(t: Tab) {
  if (!keys.has(t)) keys.set(t, Symbol())
  return keys.get(t)!
}
// 只缓存最近访问的 12 个完整结果视图。草稿、预览不淘汰，旧结果可按任务号恢复。
const recent = ref<symbol[]>([])
watch(
  active,
  (t) => {
    if (!t?.path.startsWith('/action/')) return
    const key = cacheKey(t)
    recent.value = [key, ...recent.value.filter((k) => k !== key)].slice(0, 12)
  },
  { immediate: true },
)
const actions = computed(() =>
  tabs.value.filter(
    (t) =>
      (t.path.startsWith('/action/') ||
        t.path.startsWith('/views/') ||
        t.path.startsWith('/backups')) &&
      (t === active.value || !t.cachedResult || recent.value.includes(cacheKey(t))),
  ),
)
function refresh() {
  if (actions.value.includes(active.value) || active.value.path === '/')
    active.value.refresh = (active.value.refresh ?? 0) + 1
  else revision.value++
  void session.refresh()
  void workspace.loadTasks()
  void workspace.loadConnections()
  void workspace.loadPresets()
}
watch(
  () => route.fullPath,
  (_, old) => {
    open.value = false
    if (old.endsWith('/edit') && path.value === old.slice(0, -5)) revision.value++
  },
)
const desktop = '__TAURI_INTERNALS__' in window
function shortcut(e: KeyboardEvent) {
  if (
    e.defaultPrevented ||
    e.isComposing ||
    e.keyCode === 229 ||
    e.altKey ||
    e.shiftKey ||
    !(mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey)
  )
    return
  const key = e.key.toLowerCase()
  if (desktop && (key === 'r' || key === 'w')) e.preventDefault()
  if (e.repeat || document.querySelector('dialog[open]')) return
  if (key === 'k') {
    e.preventDefault()
    finder.value?.show()
    return
  }
  if (!desktop) return
  if (key === 'w') void close(active.value)
  else if (key === 'r') refresh()
  else if (/^[1-9]$/.test(key) && tabs.value[Number(key) - 1])
    void router.push(tabs.value[Number(key) - 1].path)
  else return
  e.preventDefault()
}
window.addEventListener('keydown', shortcut)
onUnmounted(() => window.removeEventListener('keydown', shortcut))
</script>
<template>
  <header :class="{ overlay }" :data-tauri-drag-region="overlay ? 'deep' : undefined">
    <button class="menu" aria-label="导航" :aria-expanded="open" ref="menu" @click="toggle">
      ☰
    </button>
    <strong class="truncate">{{ label(active).replace(' · ', ' — ') }}</strong>
    <button class="search" aria-label="查找" @click="finder?.show()">
      <svg
        width="15"
        height="15"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        stroke-width="1.6"
      >
        <circle cx="6.5" cy="6.5" r="4.5" />
        <path d="m10 10 4 4" />
      </svg>
      <span>查找连接、动作、网络图或最近任务</span><kbd>{{ mac ? '⌘' : 'Ctrl+' }}K</kbd>
    </button>
    <div class="buttons">
      <RouterLink class="button" to="/connections/new" aria-label="新连接">＋ 新连接</RouterLink>
      <RouterLink class="button" to="/backups" aria-label="备份">备份</RouterLink>
      <button aria-label="刷新当前视图" title="刷新当前视图" @click="refresh">↻</button>
      <slot name="actions" />
    </div>
  </header>
  <div class="production" v-if="selected?.environment === 'production'">
    <strong>生产环境</strong><code>{{ address(selected) }}</code
    ><span>操作会影响线上业务</span>
  </div>
  <div class="workspace">
    <button v-if="open" class="shade" aria-label="收起导航" @click="hide" />
    <aside :class="{ open }" @keydown.esc="hide">
      <Tree
        ref="tree"
        :path="path"
        :owner="owner(active)"
        @navigate="
          (url) => {
            open = false
            navigate(url)
          }
        "
      />
      <div class="mobile-tabs">
        <strong>打开的标签</strong>
        <div class="spread" v-for="t in tabs" :key="t.path">
          <RouterLink :to="t.path" @click="hide">{{ label(t) }}</RouterLink>
          <button
            v-if="tabs.length > 1 || t.path !== '/'"
            @click="close(t)"
            :aria-label="'关闭 ' + label(t)"
          >
            ×
          </button>
        </div>
      </div>
    </aside>
    <div class="column" :inert="open">
      <Tabs :tabs="tabs" :active="active" :owner="owner" :label="label" @close="close" />
      <p v-if="session.error || Object.values(workspace.problems).some(Boolean)" class="error">
        {{ session.error || Object.values(workspace.problems).find(Boolean) }}
        <button @click="refresh">重试</button>
      </p>
      <KeepAlive v-for="t in actions" :key="cacheKey(t)">
        <ViewPane v-if="active === t" :tab="t" :aria-label="label(t)"><Home /></ViewPane>
      </KeepAlive>
      <ViewPane
        v-if="!actions.includes(active)"
        :key="revision"
        :tab="active"
        :aria-label="label(active)"
      >
        <RouterView :route="location" />
      </ViewPane>
      <div id="output" />
    </div>
  </div>
  <StatusBar :progress="active.progress"
    ><select aria-label="主题" v-model="mode">
      <option value="dark">深色</option>
      <option value="light">浅色</option>
      <option value="system">跟随系统</option>
    </select></StatusBar
  >
  <Finder ref="finder" />
  <ConnectionForm
    v-if="form"
    :key="route.path"
    :id="Number(route.params.id) || undefined"
    :back="path"
  />
</template>
