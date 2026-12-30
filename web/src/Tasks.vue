<script setup lang="ts">
import Rows from './Rows.vue'
import { useTab } from './workspace'
import { ref, watch, onUnmounted } from 'vue'
import { useSession } from './session'
import type { Summary } from './api'
const session = useSession(),
  tab = useTab(),
  rows = ref<Summary[]>([]),
  before = ref<number | undefined>(tab.before),
  next = ref<number | null>(),
  error = ref('')
watch(before, (v) => (tab.before = v))
let version = 0,
  timer: ReturnType<typeof setTimeout> | undefined
async function load() {
  const n = ++version
  try {
    const page = await session.api.tasks(before.value)
    if (n === version) {
      rows.value = page.items
      next.value = page.next
      error.value = ''
    }
  } catch (e) {
    if (n === version) error.value = String(e)
  }
}
const stop = session.listen((e) => {
  if (e.kind === 'state' && !timer)
    timer = setTimeout(() => {
      timer = undefined
      void load()
    }, 200)
})
watch(
  () => session.reset,
  () => {
    rows.value = []
    before.value = undefined
    next.value = null
    void load()
  },
)
watch([before, () => session.epoch], load, { immediate: true })
onUnmounted(() => {
  stop()
  clearTimeout(timer)
})
import StateLabel from './StateLabel.vue'
function title(r: Summary) {
  return (
    session.catalog?.plugins.find((p) => p.id === r.plugin)?.actions.find((a) => a.id === r.action)
      ?.title ?? r.action
  )
}
</script>
<template>
  <h1>任务记录</h1>
  <p class="error">{{ error }}</p>
  <Rows name="list">
    <table>
      <thead>
        <tr>
          <th>任务</th>
          <th>插件</th>
          <th>连接</th>
          <th>创建时间</th>
          <th>状态</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="r in rows" :key="r.id" :data-row="r.id">
          <td data-label="任务">
            <RouterLink :to="'/tasks/' + r.id">#{{ r.id }} · {{ title(r) }}</RouterLink>
          </td>
          <td data-label="插件">{{ r.plugin }}</td>
          <td data-label="连接">{{ r.connection_name ?? '—' }}</td>
          <td data-label="创建时间">
            {{ new Date(r.created_at).toLocaleString() }}
          </td>
          <td data-label="状态"><StateLabel :state="r.state" /></td>
        </tr>
      </tbody>
    </table>
    <p v-if="!rows.length">暂无任务</p>
  </Rows>
  <p>
    <button v-if="before" @click="before = undefined">最新任务</button>
    <button v-if="next" @click="before = next">更早任务</button>
  </p>
</template>
