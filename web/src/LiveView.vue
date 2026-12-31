<script setup lang="ts">
import { computed, onActivated, onDeactivated, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { decode, type Action, type View, type Entry } from './api'
import { isTopology, object, prepare, validate } from './schema'
import { useTab, useWorkspace } from './workspace'
import { useSession } from './session'
import { explain } from './connections'
import { capacity } from './history'
import MetricCharts from './MetricCharts.vue'
import Result from './Result.vue'
import OutputPanel from './OutputPanel.vue'
import Field from './Field.vue'

const props = defineProps<{ view: View; action: Action; plugin: string; connection: number }>()
const tab = useTab(),
  workspace = useWorkspace(),
  session = useSession()
const saved = computed(() => workspace.connection(props.connection))
const version = computed(() =>
  saved.value?.plugin === props.plugin && !saved.value.rotation_task
    ? saved.value.version
    : undefined,
)
const active = ref(true),
  visible = ref(!document.hidden)
const shown = computed(() => active.value && !tab.background && visible.value)
const seconds = ref(props.view.refresh ?? 5)
const last = ref(''),
  problem = ref(''),
  pending = ref(false),
  retry = ref(0)
const output = shallowRef<unknown>(),
  entries = shallowRef<Entry[]>([]),
  trimmed = ref(false)
const search = ref(''),
  hierarchy = ref(true)
const schema = props.action.input_schema
const prepared = prepare(schema)
const draft = ref(prepared.value),
  errors = ref<Record<string, string>>({})
const parameters = ref(!!schema.required?.length)
const fields = Object.entries(schema.properties ?? {})
const input = shallowRef<unknown>()
const switches = fields.filter(([, s]) => s.type === 'boolean' && !prepared.raw)
function apply() {
  errors.value = {}
  try {
    const value = prepared.raw
      ? decode(String(draft.value))
      : validate(schema, draft.value, errors.value)
    if (Object.keys(errors.value).length) {
      parameters.value = true
      return
    }
    input.value = value
    parameters.value = false
    refresh()
  } catch {
    errors.value = { '': '请输入有效 JSON' }
  }
}
const metrics = computed(() => {
  const data = output.value
  if (!object(data) || !Array.isArray(data.metrics)) return []
  return data.metrics
    .filter(object)
    .filter((m) => typeof m.title === 'string' && ['string', 'number'].includes(typeof m.value))
})
const rows = computed(() =>
  object(output.value) && Array.isArray(output.value.rows) ? output.value.rows : [],
)
const nested = computed(() => rows.value.some((r) => object(r) && typeof r.level === 'number'))
let timer: ReturnType<typeof setTimeout> | undefined,
  loading: ReturnType<typeof setTimeout> | undefined
let request: AbortController | undefined,
  sequence = 0
function stop() {
  clearTimeout(timer)
  clearTimeout(loading)
  pending.value = false
  request?.abort()
  request = undefined
}
async function refresh() {
  stop()
  if (!shown.value || !version.value || input.value === undefined) return
  const current = (request = new AbortController())
  loading = setTimeout(() => (pending.value = true), 300)
  try {
    const data = await session.api.view(
      props.plugin,
      props.view.id,
      props.connection,
      input.value,
      current.signal,
    )
    if (current.signal.aborted) return
    output.value = data.output
    last.value = new Date().toLocaleTimeString()
    problem.value = ''
    retry.value = 0
    const batch = data.events.map((event) => ({ ...event, id: ++sequence, task_id: 0 }))
    trimmed.value ||= data.truncated || entries.value.length + batch.length > capacity
    entries.value = entries.value.concat(batch).slice(-capacity)
  } catch (e) {
    if (current.signal.aborted) return
    problem.value = explain(e)
    retry.value = Math.min(300, (retry.value || seconds.value) * 2)
  } finally {
    if (!current.signal.aborted) {
      clearTimeout(loading)
      pending.value = false
      request = undefined
      if (seconds.value) timer = setTimeout(refresh, (retry.value || seconds.value) * 1000)
    }
  }
}
function visibility() {
  visible.value = !document.hidden
}
document.addEventListener('visibilitychange', visibility)
onActivated(() => (active.value = true))
onDeactivated(() => {
  active.value = false
  stop()
})
onBeforeUnmount(() => {
  stop()
  document.removeEventListener('visibilitychange', visibility)
})
watch(shown, (yes) => {
  if (!yes) stop()
  else if (seconds.value || !last.value) refresh()
})
watch(
  version,
  () => {
    stop()
    input.value = undefined
    output.value = undefined
    entries.value = []
    trimmed.value = false
    last.value = problem.value = ''
    retry.value = 0
    if (version.value) apply()
  },
  { immediate: true },
)
watch(seconds, () => {
  retry.value = 0
  if (seconds.value) refresh()
  else stop()
})
watch(() => tab.refresh, refresh)
</script>
<template>
  <section class="live">
    <p v-if="saved?.rotation_task" class="warn">
      ◆ 密码修改中或待确认，已暂停刷新。<RouterLink :to="'/connections/' + connection"
        >处理连接</RouterLink
      >
    </p>
    <p v-else-if="workspace.connections && !version" class="error">
      连接已删除或不适用于该插件，请从左侧选择其他连接。
    </p>
    <template v-else>
      <MetricCharts
        v-if="
          saved?.metrics_enabled &&
          workspace.plugin(plugin)?.metrics &&
          action.result_view === 'keyvalue'
        "
        :connection="saved"
        :live="metrics"
        :paused="!seconds"
      />
      <div v-else-if="metrics.length" class="metrics">
        <div v-for="m of metrics" :key="String(m.title)">
          <small>{{ m.title }}</small>
          <strong :data-tone="m.tone">{{ m.value }}</strong>
          <small class="mono">{{ m.unit }}</small>
        </div>
      </div>
      <p
        v-if="
          saved &&
          !saved.metrics_enabled &&
          workspace.plugin(plugin)?.metrics &&
          action.result_view === 'keyvalue'
        "
        class="muted"
      >
        指标采集已关闭，可在<RouterLink :to="'/connections/' + connection + '/edit'"
          >编辑连接</RouterLink
        >时开启。
      </p>
      <div class="tools live-tools">
        <template v-if="action.result_view === 'table'">
          <label
            >筛选 <input type="search" aria-label="筛选" v-model="search" placeholder="输入关键词"
          /></label>
          <template v-if="object(draft)">
            <label v-for="[key, s] in switches" :key="key"
              ><input type="checkbox" v-model="draft[key]" @change="apply" />
              {{ s.title ?? key }}</label
            >
          </template>
          <label v-if="nested"><input type="checkbox" v-model="hierarchy" /> 层级关系</label>
        </template>
        <button
          v-if="fields.length || prepared.raw || isTopology(schema)"
          @click="parameters = !parameters"
          :aria-expanded="parameters"
        >
          查询条件
        </button>
        <small v-if="last">上次成功 {{ last }}</small>
        <small v-if="pending" role="status">刷新中…</small>
        <select class="push" v-model="seconds" aria-label="刷新间隔">
          <option v-for="n in [2, 5, 15, 30]" :value="n" :key="n">每 {{ n }} 秒刷新</option>
          <option :value="0">暂停</option>
        </select>
        <button @click="refresh">↻ 刷新</button>
      </div>
      <form v-if="parameters" class="panel" @submit.prevent="apply">
        <textarea
          v-if="prepared.raw"
          aria-label="JSON 参数"
          :value="String(draft)"
          @input="draft = ($event.target as HTMLTextAreaElement).value"
        />
        <Field
          :plugin="plugin"
          v-else
          :schema="schema"
          path=""
          name=""
          required
          :errors="errors"
          v-model="draft"
        />
        <small class="error">{{ errors[''] }}</small><button>应用条件</button>
      </form>
      <p v-if="problem" role="alert" class="error">
        刷新失败 · {{ problem }} <span v-if="seconds">{{ retry }} 秒后重试</span>
      </p>
      <Result
        v-if="last"
        :live="{ search, hierarchy }"
        :data="output"
        :view="action.result_view"
        :source="{ plugin, connection_id: connection }"
        :logs="entries"
      />
    </template>
    <OutputPanel :entries="entries" :trimmed="trimmed" :hidden="!shown" />
  </section>
</template>
