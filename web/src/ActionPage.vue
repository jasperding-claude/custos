<script setup lang="ts">
import { computed, ref, nextTick, onUnmounted, shallowRef, watch } from 'vue'
import { useRouter } from 'vue-router'
import { ApiError, decode, type Action, type Confirm, type Saved, type Task } from './api'
import { brief, explain } from './connections'
import { prepare, validate } from './schema'
import { useSession } from './session'
import Field from './Field.vue'
import Presets from './Presets.vue'
import Outcome from './Outcome.vue'
import ElButton from 'element-plus/es/components/button/index'
import 'element-plus/theme-chalk/el-button.css'
const props = defineProps<{ plugin: string; action: Action; connection?: number }>()
const session = useSession(),
  router = useRouter()
const schema = props.action.input_schema
const repeat =
  session.repeat?.plugin === props.plugin &&
  session.repeat.action === props.action.id
    ? session.repeat
    : undefined
const seed = repeat?.input
session.repeat = undefined

const connections = shallowRef<Saved[]>(),
  chosen = ref(repeat?.connection_id ?? props.connection),
  problem = ref('')
const target = computed(() => connections.value?.find((c) => c.id === chosen.value))
async function list() {
  try {
    const { items } = await session.api.connections()
    connections.value = items.filter((c) => c.plugin === props.plugin)
    if (chosen.value && !target.value) {
      chosen.value = undefined
      problem.value = '原来的连接已删除，请重新选择'
    } else if (!chosen.value && connections.value.length === 1)
      chosen.value = connections.value[0].id
  } catch (e) {
    problem.value = explain(e)
  }
}
if (props.action.connection) void list()
const prepared = prepare(schema, seed)
const raw = ref(prepared.raw)
const value = ref(prepared.value)
function load(input: unknown, connection?: number) {
  if (props.action.connection && connection) chosen.value = connection
  const next = prepare(schema, input)
  raw.value = next.raw
  value.value = next.value
  errors.value = {}
  message.value = ''
}
/** 读取并校验当前填写的内容，不合格时显示原因并返回 undefined。 */
function read(): unknown {
  message.value = ''
  errors.value = {}
  let input: unknown
  try {
    input = raw.value
      ? decode(String(value.value))
      : validate(schema, value.value, errors.value)
  } catch {
    message.value = '请输入有效的 JSON'
    return
  }
  if (Object.keys(errors.value).length) {
    message.value = '请检查标记的字段'
    return
  }
  return input
}
const errors = ref<Record<string, string>>({})
const message = ref(''),
  busy = ref(false)
const dangerous = props.action.risk === 'dangerous'

// 危险动作：先执行预览，核对后输入名称才能执行。预览对应的输入和连接固定不变。
interface Preview {
  input: unknown
  connection?: number
  name: string
  task?: Task
}
const preview = shallowRef<Preview>(),
  typed = ref('')
let round = 0
const previewAction = computed(() =>
  session.catalog?.plugins
    .find((p) => p.id === props.plugin)
    ?.actions.find((a) => a.id === props.action.preview),
)
const ready = computed(
  () =>
    preview.value?.task?.state === 'succeeded' &&
    typed.value === preview.value.name,
)
function discard() {
  round++
  preview.value = undefined
  typed.value = ''
}
if (dangerous) watch([value, raw, chosen], discard, { deep: true, flush: 'sync' })
onUnmounted(discard)
async function startPreview(input: unknown) {
  discard()
  const n = round
  const connection = chosen.value
  const name = target.value?.name ?? props.action.title
  preview.value = { input, connection, name }
  try {
    const { id } = await session.api.create(
      props.plugin,
      props.action.preview!,
      input,
      connection,
    )
    const task = await session.settled(id, () => n === round)
    if (task) preview.value = { input, connection, name, task }
  } catch (e) {
    if (n !== round) return
    discard()
    fail(e)
  }
}
async function confirmed() {
  const p = preview.value
  if (!ready.value || !p?.task) return
  await execute(p.input, p.connection, {
    name: typed.value,
    preview_task: p.task.id,
  })
}
const prompt = ref<HTMLDialogElement>()
const cancelButton = ref<HTMLButtonElement>()
let previous: HTMLElement | null = null
let pending: unknown
function dismiss() {
  prompt.value?.close()
  previous?.focus()
  pending = undefined
}
function accept() {
  if (!prompt.value?.open) return
  const input = pending
  dismiss()
  void execute(input)
}
function submit() {
  if (busy.value) return
  problem.value = ''
  const input = read()
  if (props.action.connection && !target.value) {
    problem.value = '请选择连接'
    return
  }
  if (input === undefined) return
  if (dangerous) return void startPreview(input)
  if (props.action.risk === 'caution') {
    pending = input
    previous = document.activeElement instanceof HTMLElement ? document.activeElement : null
    prompt.value?.showModal()
    cancelButton.value?.focus()
    return
  }
  void execute(input)
}
async function execute(
  input: unknown,
  connection = props.action.connection ? chosen.value : undefined,
  confirm?: Confirm,
) {
  if (busy.value) return
  busy.value = true
  try {
    const task = await session.api.create(
      props.plugin,
      props.action.id,
      input,
      connection,
      confirm,
    )
    await router.push('/tasks/' + task.id)
  } catch (e) {
    if (confirm) discard()
    fail(e)
  } finally {
    busy.value = false
  }
}
async function fail(e: unknown) {
  message.value = explain(e)
  if (e instanceof ApiError && e.status === 422 && e.path !== undefined) {
    const detail = e.message + ' ' + (e.rule ?? '')
    message.value = e.path + ' ' + detail
    errors.value[e.path] = detail
    await nextTick()
    document
      .querySelector('[data-path="' + CSS.escape(e.path) + '"]')
      ?.scrollIntoView?.({ block: 'center' })
  }
}
</script>
<template>
  <RouterLink to="/">← 全部动作</RouterLink>
  <h1>{{ action.title }}</h1>
  <form class="panel" @submit.prevent="submit">
    <small
      >{{ plugin }} / {{ action.id }} ·
      输入会保存，请勿填写密码等敏感信息</small
    >
    <p v-if="schema?.title">{{ schema.title }}</p>
    <p v-if="raw && schema?.description">{{ schema.description }}</p>
    <p v-if="dangerous">此操作有风险，需先预览影响，再输入名称确认。</p>
    <div v-if="action.connection" class="field">
      <strong>连接 *</strong>
      <select v-model="chosen" aria-label="连接">
        <option :value="undefined" disabled>请选择</option>
        <option v-for="c in connections" :key="c.id" :value="c.id">
          {{ c.name }}（{{ brief(c, session.catalog?.plugins.find((p) => p.id === plugin)) }}）
        </option>
      </select>
      <small v-if="connections && !connections.length"
        >还没有可用的连接，<RouterLink to="/connections/new">新增连接</RouterLink></small
      >
      <small class="error">{{ problem }}</small>
    </div>
    <p v-if="action.risk === 'caution'">请谨慎执行此操作</p>
    <template v-if="raw"
      ><p>请以 JSON 填写参数</p>
      <textarea
        rows="18"
        aria-label="JSON 参数"
        :value="String(value)"
        @input="value = ($event.target as HTMLTextAreaElement).value"
      />
    </template>
    <Field
      v-else
      v-model="value"
      :schema="schema"
      path=""
      name=""
      required
      :errors="errors"
    />
    <p class="error" role="alert">{{ message }}</p>
    <ElButton
      type="primary"
      size="large"
      native-type="submit"
      :loading="busy || (!!preview && !preview.task)"
      :disabled="busy || (!!preview && !preview.task)"
      >{{ dangerous ? '预览影响' : '执行动作' }}</ElButton
    >
  </form>
  <section v-if="preview?.task" class="panel">
    <h2>预览结果</h2>
    <Outcome :task="preview.task" :view="previewAction?.result_view" />
    <form
      v-if="preview.task.state === 'succeeded'"
      class="field"
      @submit.prevent="confirmed"
    >
      <strong>请输入「{{ preview.name }}」以确认执行</strong>
      <small>预览 10 分钟内有效，修改参数或连接后须重新预览</small>
      <input
        v-model="typed"
        aria-label="确认名称"
        autocomplete="off"
        spellcheck="false"
      />
      <div class="buttons">
        <button type="submit" class="danger" :disabled="!ready || busy">
          {{ action.title }}
        </button>
      </div>
    </form>
  </section>
  <dialog v-if="action.risk === 'caution'" ref="prompt" aria-labelledby="confirm-title" @cancel.prevent="dismiss">
    <h2 id="confirm-title">确认执行「{{ action.title }}」？</h2>
    <p>此操作需谨慎，请确认已核对输入参数。</p>
    <div class="spread">
      <button ref="cancelButton" autofocus @click="dismiss">取消</button>
      <button @click="accept">确认执行</button>
    </div>
  </dialog>
  <Presets
    :plugin="plugin"
    :action="action.id"
    :read="read"
    :connection="action.connection ? chosen : undefined"
    @load="load"
  />
</template>
