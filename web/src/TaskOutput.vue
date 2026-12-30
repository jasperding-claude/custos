<script setup lang="ts">
import { inject, ref, shallowRef, watch, onUnmounted } from 'vue'
import type { Entry } from './api'
import { useSession } from './session'
import { tabKey } from './workspace'
import { merge, recent, capacity } from './history'
import OutputPanel from './OutputPanel.vue'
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
</script>
<template>
  <OutputPanel :id="id" :entries="entries" :trimmed="trimmed" :history-error="historyError" />
</template>
