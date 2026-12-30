<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { decode, type Schedule, type ScheduleInput } from './api'
import { useSession } from './session'
import { useWorkspace } from './workspace'
import { create, problem } from './backups'
import { address, environments } from './connections'
import { prepare, validate } from './schema'
import RuleEditor from './RuleEditor.vue'
import Field from './Field.vue'
const props = defineProps<{ schedule?: Schedule; connection?: number }>()
const emit = defineEmits<{ close: []; changed: [] }>()
const api = useSession().api,
  w = useWorkspace(),
  s = props.schedule
const choices = computed(() =>
  w.actions.filter(
    ({ a, p }) =>
      a.risk !== 'dangerous' &&
      (!props.connection ||
        (a.connection && p.id === (s?.plugin ?? w.connection(props.connection)?.plugin))),
  ),
)
const key = ref(
  s
    ? '/action/' + s.plugin + '/' + s.action
    : (choices.value.find((x) => x.a.implements === create) ?? choices.value[0])?.path,
)
const choice = computed(() => choices.value.find((x) => x.path === key.value)),
  action = computed(() => choice.value?.a)
const name = ref(s?.name ?? ''),
  enabled = ref(s?.enabled ?? true),
  catchUp = ref(s?.catch_up ?? false),
  count = ref(s ? (s.keep_count ?? '') : 7),
  days = ref(s ? (s.keep_days ?? '') : 7)
const connection = ref(s?.connection_id ?? props.connection),
  target = computed(() => w.connection(connection.value))
const cron = ref(s?.cron ?? '0 2 * * *'),
  zone = ref(s?.zone ?? Intl.DateTimeFormat().resolvedOptions().timeZone ?? 'UTC')
const valid = ref(false),
  dialog = ref<HTMLDialogElement>(),
  error = ref(''),
  busy = ref(false)
const raw = ref(false),
  value = ref<unknown>(),
  errors = ref<Record<string, string>>({})
watch(
  key,
  () => {
    if (!action.value) return
    const data = prepare(action.value.input_schema, s?.input)
    raw.value = data.raw
    value.value = data.value
    errors.value = {}
    if (target.value && target.value.plugin !== choice.value?.p.id) connection.value = undefined
  },
  { immediate: true },
)
onMounted(() => dialog.value?.showModal())
async function save() {
  if (!valid.value || !action.value || !choice.value || busy.value) return
  errors.value = {}
  error.value = ''
  let input: unknown
  try {
    input = raw.value
      ? decode(String(value.value))
      : validate(action.value.input_schema, value.value, errors.value)
  } catch {
    error.value = '请输入有效的 JSON'
    return
  }
  if (Object.keys(errors.value).length) {
    error.value = '请检查标记的字段'
    return
  }
  if (action.value.connection && (!target.value || target.value.plugin !== choice.value.p.id)) {
    error.value = '请重新选择有效连接'
    return
  }
  const retain = action.value.implements === create
  const body: ScheduleInput = {
    name: name.value,
    enabled: enabled.value,
    catch_up: catchUp.value,
    keep_count: retain && count.value !== '' ? Number(count.value) : null,
    keep_days: retain && days.value !== '' ? Number(days.value) : null,
    cron: cron.value,
    zone: zone.value,
    connection_id: action.value.connection ? connection.value! : null,
    input,
  }
  busy.value = true
  try {
    if (s) await api.updateSchedule(s.id, s.version, body)
    else await api.createSchedule(choice.value.p.id, action.value.id, body)
    dialog.value?.close()
    emit('changed')
  } catch (e) {
    error.value = problem(e)
  } finally {
    busy.value = false
  }
}
</script>
<template>
  <dialog class="wide editor" ref="dialog" aria-labelledby="edit-title" @close="emit('close')">
    <h2 id="edit-title">{{ s ? '修改' : '新增' }}计划</h2>
    <form @submit.prevent="save">
      <div class="tools">
        <label>计划名称<input v-model.trim="name" required autofocus /></label>
        <label
          >动作<select v-model="key" :disabled="!!s">
            <option v-for="x in choices" :key="x.path" :value="x.path">
              {{ x.p.name }} · {{ x.a.title }}
            </option>
          </select></label
        >
        <label v-if="action?.connection"
          >连接<select v-model="connection" required>
            <option :value="undefined" disabled>请选择</option>
            <option
              v-for="c in w.connections?.filter((c) => c.plugin === choice?.p.id)"
              :key="c.id"
              :value="c.id"
            >
              {{ c.name }}
            </option>
          </select></label
        >
      </div>
      <p
        v-if="action?.connection && target"
        :class="{ production: target.environment === 'production' }"
      >
        {{ environments[target.environment] }} · {{ address(target) }}
      </p>
      <p v-if="s?.problem" class="warn">需要处理 · {{ s.problem.message }}</p>
      <RuleEditor v-model:cron="cron" v-model:zone="zone" @valid="valid = $event" />
      <div class="tools">
        <label><input type="checkbox" v-model="enabled" />启用</label>
        <label><input type="checkbox" v-model="catchUp" />错过时补跑最近 24 小时内的最后一次</label>
      </div>
      <template v-if="action?.implements === create">
        <div class="tools">
          <label>保留最近<input v-model="count" type="number" min="1" max="1000" />份</label>
          <label>保留<input v-model="days" type="number" min="1" max="3650" />天</label>
        </div>
        <p v-if="count === '' && days === ''" role="status" class="warn">
          未设置保留上限，备份会持续占用磁盘空间。
        </p>
        <small
          >留空不设限。新备份成功后只清理本计划的备份，满足任一规则、已锁定或最近成功的一份都会保留。文件未加密。</small
        >
      </template>
      <h3>执行参数</h3>
      <small>参数以明文保存，请勿填写密码等敏感信息。</small>
      <p v-if="!action" class="error">插件或动作不可用，无法保存。</p>
      <textarea
        v-else-if="raw"
        aria-label="JSON 参数"
        :value="String(value)"
        @input="value = ($event.target as HTMLTextAreaElement).value"
      />
      <Field
        v-else
        v-model="value"
        :plugin="choice?.p.id"
        :schema="action.input_schema"
        :key="key"
        path=""
        name=""
        required
        :errors="errors"
      />
      <p role="alert" class="error">{{ error }}</p>
      <div class="buttons">
        <button class="push" type="button" @click="dialog?.close()">取消</button
        ><button class="primary" :disabled="busy || !action || !valid">保存计划</button>
      </div>
    </form>
  </dialog>
</template>
