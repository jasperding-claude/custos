<script setup lang="ts">
import NewPassword from './NewPassword.vue'
import TaskOutput from './TaskOutput.vue'
import {
  computed,
  ref,
  nextTick,
  onActivated,
  onDeactivated,
  onUnmounted,
  shallowRef,
  watch,
} from 'vue'
import Detail from './Detail.vue'
import { ApiError, decode, pretty, type Action, type Confirm, type Saved, type Task } from './api'
import { address, environments, brief, explain } from './connections'
import { isGraph } from './topology'
import { object, prepare, validate } from './schema'
import { useSession } from './session'
import Field from './Field.vue'
import Presets from './Presets.vue'
import Outcome from './Outcome.vue'
import { useTab, useWorkspace } from './workspace'

const tab = useTab(),
  workspace = useWorkspace()
const confirmDialog = ref<HTMLDialogElement>()
const confirmInput = ref<HTMLInputElement>()

const props = defineProps<{
  plugin: string
  action: Action
  connection?: number
  preset?: number
}>()
const session = useSession()
const editing = ref(!tab.output)
const result = shallowRef<Task>()
const running = computed(
  () => !!tab.output && (!result.value || ['queued', 'running'].includes(result.value.state)),
)
const schema = props.action.input_schema
function summarize(value: unknown) {
  if (isGraph(value)) return value.nodes.length + ' 个节点'
  if (Array.isArray(value)) return value.length + ' 项'
  if (typeof value === 'boolean') return value ? '是' : '否'
  return typeof value === 'object' ? '…' : String(value)
}
const summary = computed(() => {
  const input = result.value?.input
  if (!input || typeof input !== 'object') return ''
  return Object.entries(input)
    .filter(([key]) => !schema.properties?.[key]?.writeOnly)
    .slice(0, 3)
    .map(([key, v]) => (schema.properties?.[key]?.title || key) + ' ' + summarize(v))
    .join(' · ')
})
function missing() {
  tab.output = undefined
  tab.progress = undefined
  result.value = undefined
  editing.value = true
}
function loadedTask(t: Task) {
  if (
    t.plugin !== props.plugin ||
    t.action !== props.action.id ||
    (t.connection_id != null && t.connection_id !== chosen.value)
  )
    return missing()
  if (!result.value && !editing.value) load(t.input, t.connection_id ?? undefined)
  result.value = t
  if (['failed', 'interrupted'].includes(t.state)) editing.value = true
}
let alive = true
onUnmounted(() => (alive = false))
const repeat =
  session.repeat?.plugin === props.plugin && session.repeat.action === props.action.id
    ? session.repeat
    : undefined
const seed = repeat?.input
if (repeat) {
  session.repeat = undefined
  missing()
}

const connections = shallowRef<Saved[]>(),
  chosen = ref(repeat?.connection_id ?? props.connection),
  problem = ref(''),
  listing = ref(!!props.action.connection)
const loaded = ref(!props.preset)
const missingPreset = computed(
  () =>
    props.preset &&
    workspace.presets &&
    !workspace.presets.some(
      (p) => p.id === props.preset && p.action === props.action.id && p.plugin === props.plugin,
    ),
)
const target = computed(() => connections.value?.find((c) => c.id === chosen.value))
async function list() {
  try {
    const { items } = await session.api.connections()
    connections.value = items.filter((c) => c.plugin === props.plugin)
    if (chosen.value && !target.value) {
      chosen.value = undefined
      problem.value = '原来的连接已删除，请重新选择'
    } else if (!chosen.value && repeat?.connection_id === null) {
      problem.value = '原来的连接已删除，请明确选择目标连接'
    } else if (!chosen.value && connections.value.length === 1)
      chosen.value = connections.value[0].id
  } catch (e) {
    problem.value = explain(e)
  } finally {
    listing.value = false
  }
}
if (props.action.connection) {
  watch(
    chosen,
    (id, old) => {
      tab.connection = id
      if (old !== undefined && old !== id) missing()
    },
    { immediate: true },
  )
  watch(
    () => workspace.connections,
    (items) => {
      if (!items) return
      connections.value = items.filter((c) => c.plugin === props.plugin)
      if (chosen.value && !target.value) problem.value = '原来的连接已删除，请重新选择'
    },
  )
  const auto = tab.auto
  tab.auto = false
  void list().then(() => {
    if (
      auto &&
      alive &&
      !tab.background &&
      !tab.output &&
      target.value &&
      props.action.risk === 'safe' &&
      !schema.required?.length
    )
      submit()
  })
}
const prepared = prepare(schema, seed)
const raw = ref(prepared.raw)
const value = ref(prepared.value)
function load(input: unknown, connection?: number) {
  if (props.action.connection && connection) chosen.value = connection
  const next = prepare(schema, input)
  loaded.value = true
  raw.value = next.raw
  value.value = next.value
  errors.value = {}
  message.value = ''
}
function read(): unknown {
  message.value = ''
  errors.value = {}
  let input: unknown
  try {
    input = raw.value ? decode(String(value.value)) : validate(schema, value.value, errors.value)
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

interface Preview {
  input: unknown
  connection?: number
  name: string
  id?: number
  version?: number
  task?: Task
}
const preview = shallowRef<Preview>(),
  typed = ref('')
watch(
  [editing, preview, result, busy],
  () => {
    tab.cachedResult = !editing.value && !preview.value && !busy.value && !!result.value?.ended_at
  },
  { immediate: true },
)
let round = 0
const previewAction = computed(() =>
  session.catalog?.plugins
    .find((p) => p.id === props.plugin)
    ?.actions.find((a) => a.id === props.action.preview),
)
const command = computed(() => {
  const task = preview.value?.task
  const result = task?.state === 'succeeded' ? task.result : null
  return object(result) && typeof result.command === 'string' ? result.command : ''
})
const protection = computed(() => {
  const output = preview.value?.task?.result
  if (object(output) && Object.hasOwn(output, 'backup_before'))
    return output.backup_before === null
      ? '已选择跳过自动备份，被覆盖的内容可能无法找回'
      : '执行前先自动备份，备份失败将停止执行'
  return ''
})
const copied = ref('')
async function copyCommand() {
  try {
    await navigator.clipboard.writeText(command.value)
    copied.value = '已复制'
  } catch {
    copied.value = '无法访问剪贴板，请手动复制'
  }
}
const rotating = props.action.implements === 'credential.rotate/v1'
const password = ref<InstanceType<typeof NewPassword>>()
const ready = computed(
  () =>
    preview.value?.task?.state === 'succeeded' &&
    typed.value === preview.value.name &&
    (!rotating || password.value?.valid),
)
function discard() {
  confirmDialog.value?.close()
  copied.value = ''
  round++
  preview.value = undefined
  typed.value = ''
}
if (dangerous) watch([value, raw, chosen], discard, { deep: true, flush: 'sync' })
watch([() => target.value?.version, () => target.value?.rotation_task], () => {
  if (preview.value) discard()
})
onUnmounted(discard)
async function startPreview(input: unknown) {
  discard()
  input = decode(pretty(input))
  const n = round
  const connection = props.action.connection ? chosen.value : undefined
  const name = target.value?.name ?? props.action.title
  preview.value = { input, connection, name, version: target.value?.version }
  try {
    const { id } = await session.api.create(props.plugin, props.action.preview!, input, connection)
    if (n !== round) return
    preview.value = { ...preview.value, id }
    await resumePreview()
  } catch (e) {
    if (n !== round) return
    discard()
    fail(e)
  }
}
let generation = 0
async function resumePreview() {
  const p = preview.value
  if (!p?.id || tab.background) return
  const n = ++generation
  try {
    const task =
      p.task ??
      (await session.settled(
        p.id,
        () => alive && generation === n && preview.value === p && !tab.background,
      ))
    if (!task || generation !== n || preview.value !== p || tab.background) return
    preview.value = { ...p, task }
    await nextTick()
    if (!tab.background && preview.value?.task === task && !confirmDialog.value?.open) {
      confirmDialog.value?.showModal()
      if (!rotating) confirmInput.value?.focus()
    }
  } catch (e) {
    if (generation === n && preview.value === p) {
      discard()
      void fail(e)
    }
  }
}
onDeactivated(() => {
  generation++
  if (rotating) discard()
  confirmDialog.value?.close()
  prompt.value?.close()
})
onActivated(async () => {
  const next = session.repeat
  if (next?.plugin === props.plugin && next.action === props.action.id) {
    session.repeat = undefined
    discard()
    missing()
    if (next.connection_id === null && props.action.connection) {
      chosen.value = undefined
      problem.value = '原来的连接已删除，请明确选择目标连接'
    }
    load(next.input, next.connection_id ?? undefined)
    return
  }
  if (preview.value) {
    if (props.action.connection) {
      await list()
      if (problem.value) {
        discard()
        return
      }
    }
    if (preview.value?.version !== target.value?.version) discard()
    else await resumePreview()
  }
})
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
  if (tab.background) return
  if (
    target.value?.rotation_task ||
    running.value ||
    busy.value ||
    listing.value ||
    !loaded.value ||
    missingPreset.value
  )
    return
  problem.value = ''
  const input = read()
  if (props.action.connection && !target.value) {
    editing.value = true
    problem.value = '请选择连接'
    return
  }
  if (input === undefined) {
    editing.value = true
    return
  }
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
    let task: Task
    if (rotating) {
      const properties = workspace.plugin(props.plugin)?.connection?.schema.properties ?? {}
      const key = Object.keys(properties).find((k) => properties[k].writeOnly)
      if (!key || !connection || !confirm || !password.value?.valid) {
        message.value = '请核对连接和新密码'
        return
      }
      const request = session.api.rotate(
        connection,
        { [key]: password.value.take() },
        input,
        confirm,
      )
      discard()
      task = await request
    } else
      task = await session.api.create(props.plugin, props.action.id, input, connection, confirm)
    if (!alive) return
    discard()
    tab.output = task.id
    tab.progress = undefined
    tab.graph = undefined
    tab.selected = undefined
    result.value = task
    editing.value = ['failed', 'interrupted'].includes(task.state)
    if (!tab.background) {
      await nextTick()
      const main = document.querySelector('main')
      if (main) main.scrollTop = 0
    }
  } catch (e) {
    editing.value = true
    if (confirm) discard()
    if (rotating) void workspace.loadConnections()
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
    if (tab.background) return
    document
      .querySelector('[data-path="' + CSS.escape(e.path) + '"]')
      ?.scrollIntoView?.({ block: 'center' })
  }
}
</script>
<template>
  <div v-if="!editing && !missingPreset" class="run-summary">
    <strong>{{ action.title }}</strong>
    <small class="truncate mono">{{ summary }}</small>
    <button class="push" :disabled="running" @click="editing = true">修改参数</button>
    <button :disabled="running || busy || !!target?.rotation_task" @click="submit">重新执行</button>
  </div>
  <h1 v-else>{{ action.title }}</h1>
  <p v-if="missingPreset" role="alert" class="error">
    已存配置不存在或已删除，请从左侧选择其他网络图或关闭此标签。
  </p>
  <p v-if="target?.rotation_task" class="warn" role="alert">
    ◆ 密码修改中或待确认，任务和计划已暂停。
    <RouterLink :to="'/connections/' + target.id">查看并处理</RouterLink>
  </p>
  <form v-if="editing && !missingPreset" class="panel" @submit.prevent="submit">
    <p class="warn" v-if="action.implements === 'backup.create/v1'">
      备份文件未加密，可能包含敏感数据。
    </p>
    <p v-if="schema?.title">{{ schema.title }}</p>
    <p v-if="raw && schema?.description">{{ schema.description }}</p>
    <p v-if="dangerous">此操作有风险，需先预览影响，再输入名称确认。</p>
    <div v-if="action.connection" class="field">
      <strong>连接 *</strong>
      <select v-model="chosen" aria-label="连接">
        <option :value="undefined" disabled>请选择</option>
        <option v-for="c in connections" :key="c.id" :value="c.id">
          {{ c.name }}（{{
            brief(
              c,
              session.catalog?.plugins.find((p) => p.id === plugin),
            )
          }}）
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
      :plugin="plugin"
      v-else
      v-model="value"
      :schema="schema"
      path=""
      name=""
      required
      :errors="errors"
    />
    <p class="error" role="alert">{{ message }}</p>
    <button
      class="primary"
      type="submit"
      :disabled="
        busy || listing || !!target?.rotation_task || !loaded || (!!preview && !preview.task)
      "
    >
      {{ dangerous ? '预览影响' : '执行动作' }}
    </button>
    <small class="action-note"
      >{{ plugin }} / {{ action.id }} · 输入会保存，请勿填写密码等敏感信息</small
    >
  </form>
  <dialog
    v-if="preview?.task"
    class="confirm"
    ref="confirmDialog"
    aria-labelledby="danger-title"
    @cancel.prevent="discard"
  >
    <h2 class="spread" id="danger-title">
      <span>{{ target ? environments[target.environment] + ' · ' : '' }}{{ preview.name }}</span
      ><code v-if="target">{{ address(target) }}</code>
    </h2>
    <h3>{{ action.title }}</h3>

    <template v-if="command">
      <small>将执行</small>
      <div class="command spread">
        <code class="error">{{ command }}</code>
        <button type="button" @click="copyCommand">⧉ 复制</button>
        <small role="status">{{ copied }}</small>
      </div>
    </template>
    <Outcome :task="preview.task" :view="previewAction?.result_view" />
    <p v-if="protection && preview.task.state === 'succeeded'" class="warn">{{ protection }}</p>
    <p v-else-if="action.implements === 'backup.restore/v1' && preview.task.state === 'succeeded'">
      没有已有内容会被覆盖，不需要自动备份
    </p>
    <form v-if="preview.task.state === 'succeeded'" class="field" @submit.prevent="confirmed">
      <NewPassword v-if="rotating" ref="password" />
      <strong>请输入「{{ preview.name }}」以确认执行</strong>
      <small>预览 10 分钟内有效，修改参数或连接后须重新预览</small>
      <input
        ref="confirmInput"
        v-model="typed"
        aria-label="确认名称"
        autocomplete="off"
        spellcheck="false"
      />
      <div class="buttons">
        <button class="push" type="button" @click="discard">取消</button>
        <button type="submit" class="danger" :disabled="!ready || busy">
          {{ action.title }}
        </button>
      </div>
    </form>
    <button v-else @click="discard">取消</button>
  </dialog>
  <dialog
    v-if="action.risk === 'caution'"
    ref="prompt"
    aria-labelledby="confirm-title"
    @cancel.prevent="dismiss"
  >
    <h2 id="confirm-title">确认执行「{{ action.title }}」？</h2>
    <p>此操作需谨慎，请确认已核对输入参数。</p>
    <div class="spread">
      <button ref="cancelButton" autofocus @click="dismiss">取消</button>
      <button @click="accept">确认执行</button>
    </div>
  </dialog>
  <Detail
    v-if="tab.output && !missingPreset"
    :key="tab.output"
    :hide-result="editing"
    inline
    :id="tab.output"
    @loaded="loadedTask"
    @missing="missing"
  />
  <Presets
    v-if="!missingPreset && !rotating"
    v-show="editing"
    :key="tab.output && !loaded ? 'restore' : 'edit'"
    :preset="tab.output || loaded ? undefined : preset"
    :plugin="plugin"
    :action="action.id"
    :read="read"
    :connection="action.connection ? chosen : undefined"
    @load="load"
  />
  <TaskOutput
    v-if="preview?.id && !tab.background && !tab.output"
    :key="preview.id"
    :id="preview.id"
  />
</template>
