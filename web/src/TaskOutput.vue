<script setup lang="ts">
import { computed, inject, ref, shallowRef, watch, onUnmounted } from 'vue'
import type { Entry } from './api'
import { useSession } from './session'
import { tabKey } from './workspace'
import { merge, recent, capacity } from './history'
import LogView from './LogView.vue'
const props = defineProps<{ id: number }>()
const emit = defineEmits<{ refresh: []; update: [items: Entry[], latest?: Entry] }>()
const tab = inject(tabKey, undefined),
  session = useSession()
const entries = shallowRef<Entry[]>([]),
  latest = shallowRef<Entry>(),
  trimmed = ref(false),
  historyError = ref('')
watch(entries, (items) => {
  emit('update', items, latest.value)
  if (tab) {
    const last = items.at(-1)
    const m = latest.value?.payload
    tab.progress =
      last?.kind === 'state' && last.payload.state !== 'running'
        ? undefined
        : m
          ? [m.message, m.percent == null ? '' : m.percent + '%'].join(' ')
          : undefined
  }
})
let generation = 0,
  pending: Entry[] = [],
  timer: ReturnType<typeof setTimeout> | undefined
function append(batch: Entry[]) {
  for (const e of batch)
    if (e.kind === 'progress' && e.id > (latest.value?.id ?? 0)) latest.value = e
  const result = merge(entries.value, batch)
  entries.value = result.items
  trimmed.value ||= result.trimmed
}
async function load() {
  const id = ++generation
  emit('refresh')
  try {
    const page = await recent(session.api, props.id, () => id === generation)
    if (id === generation) {
      append(page.items)
      trimmed.value ||= page.trimmed
      historyError.value = ''
    }
  } catch (e) {
    if (id === generation) historyError.value = String(e)
  }
}
let stateChanged = false
const stop = session.listen((e) => {
  if (e.task_id !== props.id) return
  stateChanged ||= e.kind === 'state'
  pending.push(e)
  if (pending.length > 2 * capacity) {
    pending = pending.slice(-capacity)
    trimmed.value = true
  }
  if (!timer)
    timer = setTimeout(() => {
      timer = undefined
      append(pending)
      if (stateChanged) emit('refresh')
      stateChanged = false
      pending = []
    }, 100)
})
watch(
  () => session.reset,
  () => {
    generation++

    stateChanged = false
    latest.value = undefined

    paused.value = undefined
    entries.value = []
    pending = []
    trimmed.value = false
    emit('refresh')
  },
  { flush: 'sync' },
)
watch(() => tab?.refresh, load)
watch(() => session.epoch, load, { immediate: session.epoch > 0 })
if (!session.epoch) emit('refresh')
onUnmounted(() => {
  generation++

  stop()
  clearTimeout(timer)
})

const narrow = globalThis.matchMedia?.('(max-width:899px)')
const collapsed = ref(narrow?.matches ?? false)
function resetPanel(e: MediaQueryListEvent) {
  collapsed.value = e.matches
}
narrow?.addEventListener?.('change', resetPanel)
onUnmounted(() => narrow?.removeEventListener?.('change', resetPanel))
const height = ref(132),
  paused = shallowRef<Entry[]>()
const shown = computed(() => paused.value ?? entries.value)
function resize(n: number) {
  height.value = Math.max(66, Math.min(n, maxHeight))
}
const logs = ref<InstanceType<typeof LogView>>()
const maxHeight = window.innerHeight * 0.5
let start = 0
function down(e: PointerEvent) {
  start = e.clientY + height.value
  ;(e.target as HTMLElement).setPointerCapture(e.pointerId)
}
</script>
<template>
  <Teleport defer to="#output" :disabled="!tab">
    <section class="output">
      <div
        v-if="!collapsed"
        role="separator"
        aria-label="调整输出高度"
        tabindex="0"
        :aria-valuenow="height"
        aria-valuemin="66"
        :aria-valuemax="maxHeight"
        @pointerdown="down"
        @pointermove="
          (e) => {
            if ((e.target as HTMLElement).hasPointerCapture(e.pointerId)) resize(start - e.clientY)
          }
        "
        @keydown.up.prevent="resize(height + 22)"
        @keydown.down.prevent="resize(height - 22)"
      />
      <div class="tools">
        <button :aria-expanded="!collapsed" @click="collapsed = !collapsed">
          输出 #{{ id }} {{ collapsed ? '▴' : '▾' }}
        </button>
        <small v-if="trimmed">早期事件已截断，最多 {{ capacity }} 条</small>
        <button
          v-if="!collapsed"
          class="push"
          :aria-pressed="!!paused"
          @click="paused = paused ? undefined : entries"
        >
          {{ paused ? '继续' : 'Ⅱ 暂停' }}
        </button>
        <button v-if="!collapsed" @click="logs?.copy()">⧉ 复制</button>
      </div>
      <p class="error">{{ historyError }}</p>
      <LogView v-if="!collapsed" ref="logs" :height="height" :entries="shown" />
    </section>
  </Teleport>
</template>
