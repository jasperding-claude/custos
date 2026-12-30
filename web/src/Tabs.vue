<script setup lang="ts">
import { ref, watch, nextTick } from 'vue'
import { useRouter } from 'vue-router'
import { useWorkspace, type Tab } from './workspace'
import { marker } from './connections'
const props = defineProps<{
  tabs: Tab[]
  active: Tab
  label: (t: Tab) => string
  owner: (t: Tab) => number | undefined
}>()
const emit = defineEmits<{ close: [tab: Tab] }>()
const list = ref<HTMLElement>(),
  router = useRouter(),
  workspace = useWorkspace()
function status(t: Tab) {
  const c = workspace.connection(props.owner(t))
  return c && marker(c)
}
function reveal(focus = false) {
  const el = list.value?.querySelector<HTMLElement>('[aria-selected=true]')
  el?.parentElement?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' })
  if (focus) el?.focus()
}
watch(
  () => props.label(props.active),
  () => void nextTick(() => reveal()),
)
watch(
  () => props.active,
  () => void nextTick(() => reveal(!!list.value?.contains(document.activeElement))),
  { immediate: true },
)
function scroll(e: WheelEvent) {
  const el = list.value
  if (!el || e.ctrlKey || e.shiftKey || e.deltaX || el.scrollWidth <= el.clientWidth) return
  e.preventDefault()
  el.scrollLeft += e.deltaY
}
function key(e: KeyboardEvent, i: number) {
  if (e.isComposing) return
  const n = props.tabs.length
  if (e.key === 'Delete') return emit('close', props.tabs[i])
  const j = (
    { ArrowLeft: (i + n - 1) % n, ArrowRight: (i + 1) % n, Home: 0, End: n - 1 } as Record<
      string,
      number
    >
  )[e.key]
  if (j !== undefined) {
    e.preventDefault()
    void router.push(props.tabs[j].path).then(() => reveal(true))
  }
}
</script>
<template>
  <div class="tabs" ref="list" role="tablist" @wheel="scroll" aria-label="打开的视图">
    <div v-for="(t, i) in tabs" :key="t.path" role="presentation">
      <button
        role="tab"
        :aria-selected="active === t"
        :tabindex="active === t ? 0 : -1"
        :aria-controls="active === t ? 'current-view' : undefined"
        @keydown="key($event, i)"
        @click="router.push(t.path)"
      >
        <span v-if="status(t)" :class="status(t)?.tone" :aria-label="status(t)?.label">{{
          status(t)?.icon
        }}</span>
        <span v-else-if="t.path === '/'">⌂</span> {{ label(t) }}
      </button>
      <button
        v-if="tabs.length > 1 || t.path !== '/'"
        :aria-label="'关闭 ' + label(t)"
        @click="emit('close', t)"
      >
        ×
      </button>
    </div>
  </div>
</template>
