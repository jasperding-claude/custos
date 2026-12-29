<script setup lang="ts">
import { computed, ref, shallowRef, watch, onUnmounted } from 'vue'
import { ApiError, pretty, type Task, type Entry } from './api'
import { useSession, labels } from './session'
import { merge, recent, capacity } from './history'
import Result from './Result.vue'
import LogView from './LogView.vue'
const props = defineProps<{ id: number }>()
const session = useSession()
const task = shallowRef<Task>(),
  entries = shallowRef<Entry[]>([]),
  trimmed = ref(false)
const error = ref(''),
  historyError = ref(''),
  busy = ref(false)
const latest = shallowRef<Entry>()
const progress = computed(() => latest.value?.payload)
const action = computed(() =>
  session.catalog?.plugins
    .find((p) => p.id === task.value?.plugin)
    ?.actions.find((a) => a.id === task.value?.action),
)
let generation = 0,
  version = 0,
  pending: Entry[] = [],
  timer: ReturnType<typeof setTimeout> | undefined
function append(batch: Entry[]) {
  for (const e of batch)
    if (e.kind === 'progress' && e.id > (latest.value?.id ?? 0))
      latest.value = e
  const result = merge(entries.value, batch)
  entries.value = result.items
  trimmed.value ||= result.trimmed
}
async function refresh() {
  const n = ++version
  try {
    const t = await session.api.task(props.id)
    if (n === version) {
      task.value = t
      error.value = ''
    }
  } catch (e) {
    if (n === version) error.value = String(e)
  }
}
async function load() {
  const id = ++generation
  void refresh()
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
      if (stateChanged) void refresh()
      stateChanged = false
      pending = []
    }, 100)
})
watch(
  () => session.reset,
  () => {
    generation++
    version++
    stateChanged = false
    latest.value = undefined
    task.value = undefined
    entries.value = []
    pending = []
    trimmed.value = false
    void refresh()
  },
  { flush: 'sync' },
)
watch(() => session.epoch, load, { immediate: session.epoch > 0 })
if (!session.epoch) void refresh()
onUnmounted(() => {
  generation++
  version++
  stop()
  clearTimeout(timer)
})
async function cancel() {
  if (busy.value) return
  busy.value = true
  try {
    await session.api.cancel(props.id)
    await refresh()
  } catch (e) {
    if (e instanceof ApiError && e.status === 409) await refresh()
    else error.value = String(e)
  } finally {
    busy.value = false
  }
}
import StateLabel from './StateLabel.vue'
</script>
<template>
  <RouterLink to="/tasks">← 任务记录</RouterLink>
  <p class="error">{{ error }}</p>
  <template v-if="task">
    <h1>#{{ id }} · {{ action?.title || task.action }}</h1>
    <section class="panel">
      <div class="spread">
        <strong><StateLabel :state="task.state" /></strong>
        <button
          v-if="['running', 'queued'].includes(task.state)"
          :disabled="busy"
          @click="cancel"
        >
          取消任务
        </button>
      </div>
      <small
        >{{ task.plugin }} · {{ task.plugin_version }} /
        {{ new Date(task.created_at).toLocaleString()
        }}<template v-if="task.connection_name">
          / 连接：{{ task.connection_name }}</template
        ></small
      >
      <template v-if="progress"
        ><p>
          {{ progress.message }}
          {{ progress.percent != null ? progress.percent + '%' : '' }}
        </p>
        <progress max="100" :value="progress.percent ?? undefined"
      /></template>
      <div v-if="['failed', 'interrupted'].includes(task.state)" class="error">
        <h2
          v-if="
            task.error_message?.includes('结果未知') ||
            ['cancel_timeout', 'closed', 'exited'].includes(
              task.error_code ?? '',
            ) ||
            task.state === 'interrupted'
          "
        >
          ⚠ 执行结果未知，请核实后再试
        </h2>
        {{ task.error_code }} {{ task.error_message || labels[task.state] }}
      </div>
    </section>
    <section v-if="task.state === 'succeeded'" class="panel">
      <h2>执行结果</h2>
      <Result :view="action?.result_view" :data="task.result" :logs="entries" :source="task" />
    </section>
    <section class="panel">
      <h2>实时日志</h2>
      <p class="error">{{ historyError }}</p>
      <p v-if="trimmed">
        早期事件已截断，仅显示最近部分（最多 {{ capacity }} 条）
      </p>
      <LogView :entries="entries" />
    </section>
    <section class="panel">
      <h2>本次输入</h2>
      <pre>{{ pretty(task.input) }}</pre>
      <RouterLink
        v-if="action"
        :to="'/action/' + task.plugin + '/' + task.action"
        @click="session.repeat = task"
        >以相同参数再次执行</RouterLink
      >
    </section>
  </template>
</template>
