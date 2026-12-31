<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref, shallowRef, watch } from 'vue'
import { useRouter } from 'vue-router'
import { ApiError, decode, type Draft, type Environment, type Saved, type Task } from './api'
import { explain, split } from './connections'
import { prepare, validate } from './schema'
import { useSession } from './session'
import { useWorkspace } from './workspace'
import Field from './Field.vue'
import Outcome from './Outcome.vue'
const props = defineProps<{ id?: number; back?: string }>()
const workspace = useWorkspace()
const dialog = ref<HTMLDialogElement>(),
  environment = ref<Environment>('production')
onMounted(() => {
  dialog.value?.showModal()
  dialog.value?.querySelector<HTMLElement>('input,select:not(:disabled),button')?.focus()
})
function cancel() {
  forget()
  void router.replace(props.back ?? '/')
}
const session = useSession(),
  router = useRouter()
const saved = shallowRef<Saved>(),
  plugin = ref(''),
  name = ref(''),
  collect = ref(true),
  raw = ref(false),
  value = ref<unknown>(),
  // 敏感值只存在于此处，保存成功或离开页面时清除。
  secrets = ref<Record<string, string>>({}),
  cleared = ref<Record<string, boolean>>({}),
  errors = ref<Record<string, string>>({}),
  message = ref(''),
  conflict = ref(false),
  busy = ref(''),
  test = shallowRef<Task>()
let alive = true,
  round = 0
function forget() {
  for (const el of dialog.value?.querySelectorAll<HTMLInputElement>('input[type=password]') ?? [])
    el.value = ''
  secrets.value = {}
  cleared.value = {}
}
onBeforeUnmount(() => {
  dialog.value?.close()
  alive = false
  forget()
})
const choices = computed(() => session.catalog?.plugins.filter((p) => p.connection) ?? [])
const spec = computed(() => choices.value.find((p) => p.id === plugin.value))
const parts = computed(() => spec.value?.connection && split(spec.value.connection.schema))
function reset(config?: unknown) {
  forget()
  errors.value = {}
  message.value = ''
  test.value = undefined
  if (!parts.value) return
  const next = prepare(parts.value.plain, config)
  raw.value = next.raw
  value.value = next.value
}
async function load() {
  conflict.value = false
  try {
    const c = await session.api.connection(props.id!)
    saved.value = c
    name.value = c.name
    collect.value = c.metrics_enabled !== false
    environment.value = c.environment
    plugin.value = c.plugin
    reset(c.config)
  } catch (e) {
    message.value = explain(e)
  }
}
watch(plugin, () => {
  if (!props.id) reset()
})
// 等插件列表就绪后再生成表单。之后刷新列表不影响已填写的内容。
watch(
  () => !!session.catalog,
  (ready) => {
    if (!ready || parts.value) return
    if (props.id) void load()
    else if (choices.value.length === 1) plugin.value = choices.value[0].id
  },
  { immediate: true },
)
const isSet = (key: string) => saved.value?.secrets.includes(key) ?? false
function read(needName: boolean): Draft | undefined {
  errors.value = {}
  message.value = ''
  if (!parts.value) return
  let config: unknown
  try {
    config = raw.value
      ? decode(String(value.value))
      : validate(parts.value.plain, value.value, errors.value, '/config')
  } catch {
    message.value = '请输入有效的 JSON'
    return
  }
  if (needName && !name.value.trim()) errors.value['/name'] = '请填写此项'
  const changed: Draft['secrets'] = {}
  for (const { key, required } of parts.value.secrets) {
    if (secrets.value[key]) changed[key] = secrets.value[key]
    else if (cleared.value[key]) changed[key] = null
    else if (required && !isSet(key)) errors.value['/secrets/' + key] = '请填写此项'
  }
  if (Object.keys(errors.value).length) {
    message.value = '请检查标记的字段'
    return
  }
  return {
    metrics_enabled: spec.value?.metrics ? collect.value : undefined,
    environment: environment.value,
    name: name.value.trim() || '未保存的连接',
    plugin: plugin.value,
    config,
    secrets: changed,
  }
}
function failed(e: unknown) {
  message.value = explain(e)
  if (!(e instanceof ApiError)) return
  conflict.value = e.code === 'connection_conflict'
  if (e.code === 'connection_exists') errors.value['/name'] = e.message
  else if (e.path) errors.value[e.path] = message.value
}
async function tryOut() {
  const draft = read(false)
  if (!draft || busy.value) return
  busy.value = 'test'
  test.value = undefined
  const n = ++round
  try {
    const task = await session.api.testDraft(draft, props.id)
    draft.secrets = {}
    const done = await session.settled(task.id, () => alive && n === round)
    if (done) test.value = done
  } catch (e) {
    failed(e)
  } finally {
    draft.secrets = {}
    busy.value = ''
  }
}
async function save() {
  const draft = read(true)
  if (!draft || busy.value) return
  busy.value = 'save'
  try {
    const c = props.id
      ? await session.api.updateConnection(props.id, saved.value!.version, draft)
      : await session.api.createConnection(draft)
    forget()
    workspace.connections = [...(workspace.connections ?? []).filter((x) => x.id !== c.id), c].sort(
      (a, b) => a.id - b.id,
    )
    void workspace.loadConnections()
    if (alive) await router.replace('/connections/' + c.id)
  } catch (e) {
    failed(e)
  } finally {
    draft.secrets = {}
    busy.value = ''
  }
}
</script>
<template>
  <dialog
    ref="dialog"
    class="connection-form"
    aria-labelledby="connection-title"
    @cancel.prevent="cancel"
  >
    <h2 id="connection-title">{{ id ? '编辑连接' : '新连接' }}</h2>
    <p v-if="!session.catalog" class="loading">正在加载插件…</p>
    <p v-else-if="!choices.length">没有安装需要连接的插件</p>
    <form v-else class="compact" autocomplete="off" @submit.prevent="save">
      <div class="field">
        <strong>类型 *</strong>
        <select v-model="plugin" aria-label="类型" :disabled="!!id">
          <option value="" disabled>请选择</option>
          <option v-for="p in choices" :key="p.id" :value="p.id">{{ p.name }}</option>
        </select>
      </div>
      <template v-if="parts && value !== undefined">
        <div class="field" data-path="/name">
          <strong>名称 *</strong>

          <input v-model="name" aria-label="名称" maxlength="100" />
          <small class="error">{{ errors['/name'] }}</small>
        </div>
        <div class="field">
          <strong>环境 *</strong
          ><select aria-label="环境" required v-model="environment">
            <option value="production">生产环境</option>
            <option value="test">测试环境</option>
          </select>
        </div>
        <label v-if="spec?.metrics" class="field">
          <strong>指标采集</strong>
          <span><input type="checkbox" v-model="collect" /> 每 30 秒采集，保留 7 天</span>
        </label>
        <template v-if="raw">
          <p>请以 JSON 填写参数</p>
          <textarea
            rows="12"
            aria-label="JSON 参数"
            :value="String(value)"
            @input="value = ($event.target as HTMLTextAreaElement).value"
          />
        </template>
        <Field
          :plugin="plugin"
          v-else
          v-model="value"
          :schema="{ ...parts.plain, title: undefined }"
          path="/config"
          name=""
          required
          :errors="errors"
        />
        <div v-for="s in parts.secrets" :key="s.key" class="field" :data-path="'/secrets/' + s.key">
          <strong>{{ s.title }}{{ s.required ? ' *' : '' }}</strong>

          <input
            v-model="secrets[s.key]"
            :title="s.description"
            type="password"
            autocomplete="new-password"
            spellcheck="false"
            :aria-label="s.title"
            :disabled="cleared[s.key]"
            :placeholder="isSet(s.key) ? '已设置，留空表示不修改' : ''"
          />
          <label v-if="isSet(s.key) && !s.required" class="check"
            ><input v-model="cleared[s.key]" type="checkbox" /> 清除已保存的内容</label
          >
          <small class="error">{{ errors['/secrets/' + s.key] }}</small>
        </div>
        <Outcome
          v-if="test"
          :task="test"
          :view="spec?.actions.find((a) => a.id === spec?.connection?.test)?.result_view"
        />
      </template>
      <p class="error" role="alert">
        {{ message }}
        <button v-if="conflict" type="button" @click="load">载入最新内容</button>
      </p>
      <div class="buttons">
        <button type="button" :disabled="!!busy || !parts" @click="tryOut">
          {{ busy === 'test' ? '正在测试…' : '测试连接' }}
        </button>
        <button class="push" type="button" @click="cancel">取消</button>
        <button type="submit" class="primary" :disabled="!!busy || !parts">
          {{ busy === 'save' ? '正在保存…' : '保存' }}
        </button>
      </div>
    </form>
    <button v-if="!choices.length" @click="cancel">取消</button>
  </dialog>
</template>
