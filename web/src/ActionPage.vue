<script setup lang="ts">
import { computed, ref, nextTick } from 'vue'
import { useRouter } from 'vue-router'
import { ApiError, decode, type Action } from './api'
import { prepare, validate } from './schema'
import { useSession } from './session'
import Field from './Field.vue'
import Presets from './Presets.vue'
import ElButton from 'element-plus/es/components/button/index'
import 'element-plus/theme-chalk/el-button.css'
const props = defineProps<{ plugin: string; action: Action }>()
const session = useSession(),
  router = useRouter()
const schema = props.action.input_schema
const seed =
  session.repeat?.plugin === props.plugin &&
  session.repeat.action === props.action.id
    ? session.repeat.input
    : undefined
session.repeat = undefined
const prepared = prepare(schema, seed)
const raw = ref(prepared.raw)
const value = ref(prepared.value)
function load(input: unknown) {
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
// 选择连接与确认危险操作的界面尚未提供。
const blocked = computed(() =>
  props.action.risk === 'dangerous'
    ? '危险动作需预览并确认，当前界面暂不支持执行。'
    : props.action.connection
      ? '此动作需选择连接，当前界面暂不支持执行。'
      : '',
)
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
  if (busy.value || blocked.value) return
  const input = read()
  if (input === undefined) return
  if (props.action.risk === 'caution') {
    pending = input
    previous = document.activeElement instanceof HTMLElement ? document.activeElement : null
    prompt.value?.showModal()
    cancelButton.value?.focus()
    return
  }
  void execute(input)
}
async function execute(input: unknown) {
  if (busy.value || blocked.value) return
  busy.value = true
  try {
    const task = await session.api.create(props.plugin, props.action.id, input)
    await router.push('/tasks/' + task.id)
  } catch (e) {
    message.value = String(e)
    if (e instanceof ApiError && e.status === 422 && e.path !== undefined) {
      const detail = e.message + ' ' + (e.rule ?? '')
      message.value = e.path + ' ' + detail
      errors.value[e.path] = detail
      await nextTick()
      document
        .querySelector('[data-path="' + CSS.escape(e.path) + '"]')
        ?.scrollIntoView?.({ block: 'center' })
    }
  } finally {
    busy.value = false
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
    <p v-if="blocked">{{ blocked }}</p>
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
      :loading="busy"
      :disabled="busy || !!blocked"
      >执行动作</ElButton
    >
  </form>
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
    @load="load"
  />
</template>
