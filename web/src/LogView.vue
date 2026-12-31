<script setup lang="ts">
import { computed, ref, watch, shallowRef, onMounted, onUnmounted } from 'vue'
import { labels } from './session'
import type { Entry } from './api'
const props = defineProps<{ entries: Entry[]; height?: number }>()
const phone = globalThis.matchMedia?.('(max-width:639px)')
const line = ref(phone?.matches ? 44 : 22)
function updateSize(e: MediaQueryListEvent) {
  line.value = e.matches ? 44 : 22
}
phone?.addEventListener?.('change', updateSize)
onUnmounted(() => phone?.removeEventListener?.('change', updateSize))
const copied = ref('')
async function copy() {
  try {
    await navigator.clipboard.writeText(props.entries.map(message).join('\n'))
    copied.value = '已复制'
  } catch {
    copied.value = '无法访问剪贴板，请手动复制'
    manual.value = true
  }
}
const manual = ref(false)
defineExpose({ copy })
const box = ref<HTMLElement>(),
  start = ref(0),
  follow = ref(true),
  selected = shallowRef<Entry>()
function scroll() {
  // 标签切走后，已排队的滚动事件仍会触发，此时元素已卸载。
  const el = box.value
  if (!el) return
  start.value = Math.max(0, Math.floor(el.scrollTop / line.value) - 2)
  follow.value = el.scrollHeight - el.clientHeight - el.scrollTop < 5
}
function followTail() {
  if (box.value && follow.value) {
    box.value.scrollTop = box.value.scrollHeight
    scroll()
  }
}
onMounted(followTail)
watch([line, () => props.height], () => (follow.value ? followTail() : scroll()), { flush: 'post' })
watch(
  () => props.entries,
  (items) => {
    if (selected.value && !items.some((e) => e.id === selected.value?.id))
      selected.value = undefined
    followTail()
  },
  { flush: 'post' },
)
const visible = computed(() =>
  props.entries.slice(start.value, start.value + Math.ceil((props.height ?? 264) / line.value) + 4),
)
function message(e: Entry) {
  return [
    new Date(e.created_at).toLocaleTimeString(),
    e.payload.level === 'warn'
      ? '⚠ warn'
      : e.payload.level === 'error'
        ? '✕ error'
        : e.payload.level,
    e.payload.message ?? labels[e.payload.state ?? ''],
  ].join(' ')
}
</script>
<template>
  <small role="status">{{ copied }}</small>
  <textarea v-if="manual" readonly aria-label="日志内容" :value="entries.map(message).join('\n')" />
  <div
    ref="box"
    class="logs"
    role="log"
    aria-label="任务日志"
    :style="{ height: (height ?? 264) + 'px' }"
    @scroll="scroll"
  >
    <div
      :style="{
        height: entries.length * line + 'px',
        paddingTop: start * line + 'px',
      }"
    >
      <button
        v-for="e in visible"
        :style="{ height: line + 'px' }"
        :key="e.id"
        :data-level="e.payload.level"
        @click="selected = selected === e ? undefined : e"
      >
        {{ message(e) }}
      </button>
    </div>
  </div>
  <pre v-if="selected">{{ message(selected) }}</pre>
</template>
