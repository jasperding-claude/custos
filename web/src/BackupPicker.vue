<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import type { Backup } from './api'
import { useSession } from './session'
import { stamp, size, status, usable, problem } from './backups'
const props = defineProps<{ plugin: string; label: string }>()
const model = defineModel<unknown>()
const api = useSession().api
const rows = shallowRef<Backup[]>([]),
  extra = shallowRef<Backup>(),
  next = ref<number | null>(),
  busy = ref(false),
  error = ref(''),
  missing = ref('')
const options = computed(() =>
  extra.value && !rows.value.some((b) => b.id === extra.value?.id)
    ? [extra.value, ...rows.value]
    : rows.value,
)
const selected = computed(() => options.value.find((b) => String(b.id) === String(model.value)))
const input = ref<HTMLSelectElement>()
watch([model, selected, input], () => {
  input.value?.setCustomValidity(
    model.value && (!selected.value || !usable(selected.value)) ? '请选择可用的备份' : '',
  )
})
async function more() {
  busy.value = true
  error.value = ''
  try {
    const page = await api.backups(next.value ?? undefined)
    rows.value = [...rows.value, ...page.items.filter((b) => b.plugin === props.plugin)]
    next.value = page.next
  } catch (e) {
    error.value = problem(e)
  } finally {
    busy.value = false
  }
}
void more()
watch(
  model,
  async (value, _, cleanup) => {
    let current = true
    cleanup(() => (current = false))
    missing.value = ''
    if (!value || selected.value) return
    try {
      const b = await api.backup(Number(value))
      if (!current) return
      if (b.plugin === props.plugin) extra.value = b
      else missing.value = '该编号属于其他插件，请重新选择'
    } catch (e) {
      if (current) missing.value = problem(e)
    }
  },
  { immediate: true },
)
</script>
<template>
  <select
    ref="input"
    :aria-label="label"
    :aria-invalid="!!model && (!selected || !usable(selected))"
    :value="model == null ? '' : String(model)"
    @change="model = Number(($event.target as HTMLSelectElement).value) || undefined"
  >
    <option value="">请选择备份</option>
    <option v-if="model && !selected" :value="String(model)" disabled>
      #{{ model }} {{ missing || '读取中' }}
    </option>
    <option v-for="b in options" :key="b.id" :value="String(b.id)" :disabled="!usable(b)">
      #{{ b.id }} · {{ b.current_connection_name || b.connection_name }} ·
      {{ stamp(b.created_at) }} · {{ size(b.size) }} · {{ status(b) }} {{ b.note }}
    </option>
  </select>
  <small v-if="selected"
    >#{{ selected.id }} · {{ selected.connection_name }} · {{ stamp(selected.created_at) }} ·
    {{ size(selected.size) }} · {{ status(selected) }}</small
  >
  <small v-if="!busy && !options.length && !error"
    >当前页没有此插件的备份{{ next ? '，请继续加载' : '，请先备份' }}</small
  >
  <small role="alert" class="error">{{
    error || missing || (selected && !usable(selected) ? '备份不可用，请重新选择' : '')
  }}</small>
  <button v-if="next || error" type="button" :disabled="busy" @click="more">
    {{ error ? '重试' : '加载更多备份' }}
  </button>
</template>
