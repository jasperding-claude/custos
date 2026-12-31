<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import { useSession } from './session'
import type { RulePreview } from './api'
import { stamp, problem } from './backups'
const api = useSession().api
const cron = defineModel<string>('cron', { required: true })
const zone = defineModel<string>('zone', { required: true })
const emit = defineEmits<{ valid: [ok: boolean] }>()
const modes = ['每天', '每周', '每月', '每 N 小时', '自定义']
const mode = ref('自定义'),
  hour = ref(2),
  minute = ref(0),
  weekday = ref(1),
  date = ref<number | 'L'>(1),
  step = ref(2)
function parse(
  text: string,
):
  | {
      mode: string
      minute: number
      hour?: number
      date?: number | 'L'
      weekday?: number
      step?: number
    }
  | undefined {
  const fields = text.trim().split(/\s+/)
  const [m, h, d, month, w] = fields
  const number = (v: string, low: number, high: number) =>
    /^\d+$/.test(v) && +v >= low && +v <= high
  if (fields.length !== 5 || month !== '*' || !number(m, 0, 59)) return
  if (h.startsWith('*/') && number(h.slice(2), 1, 23) && d === '*' && w === '*')
    return { mode: '每 N 小时', step: +h.slice(2), minute: +m }
  if (!number(h, 0, 23)) return
  const time = { hour: +h, minute: +m }
  if (d === '*' && w === '*') return { ...time, mode: '每天' }
  if (d === '*' && number(w, 0, 7)) return { ...time, mode: '每周', weekday: +w % 7 }
  if (w === '*' && d.toUpperCase() === 'L') return { ...time, mode: '每月', date: 'L' }
  if (w === '*' && number(d, 1, 31)) return { ...time, mode: '每月', date: +d }
}
const common = computed(() => parse(cron.value))
function apply(next?: string) {
  const rule = common.value
  if (!rule || next === '自定义') {
    mode.value = '自定义'
    return
  }
  minute.value = rule.minute
  if (rule.hour != null) hour.value = rule.hour
  if (rule.weekday != null) weekday.value = rule.weekday
  if (rule.date != null) date.value = rule.date
  if (rule.step != null) step.value = rule.step
  mode.value = mode.value === '自定义' ? rule.mode : (next ?? rule.mode)
}
apply()
watch([mode, hour, minute, weekday, date, step], () => {
  if (mode.value === '自定义') return
  cron.value = [
    minute.value,
    mode.value === '每 N 小时' ? '*/' + step.value : hour.value,
    mode.value === '每月' ? date.value : '*',
    '*',
    mode.value === '每周' ? weekday.value : '*',
  ].join(' ')
})
const preview = shallowRef<RulePreview>(),
  error = ref('')
watch(
  [cron, zone],
  async ([text, tz], _, cleanup) => {
    let active = true
    cleanup(() => (active = false))
    preview.value = undefined
    error.value = ''
    emit('valid', false)
    try {
      const result = await api.previewSchedule(text, tz)
      if (!active) return
      preview.value = result
      emit('valid', true)
    } catch (e) {
      if (active) error.value = problem(e)
    }
  },
  { immediate: true },
)
const pad = (n: number) => String(n).padStart(2, '0')
</script>
<template>
  <div class="tools">
    <label
      >时间规则<select :value="mode" @change="apply(($event.target as HTMLSelectElement).value)">
        <option
          v-for="v in modes"
          :key="v"
          :disabled="mode === '自定义' && v !== '自定义' && v !== common?.mode"
        >
          {{ v }}
        </option>
      </select></label
    >
    <template v-if="mode === '自定义'">
      <label>表达式<input v-model="cron" placeholder="分 时 日 月 星期" /></label>
      <small v-if="!common">该规则无法用常用选项表示，请继续编辑表达式</small>
    </template>
    <template v-else>
      <label v-if="mode === '每周'"
        >星期<select v-model="weekday">
          <option v-for="(v, i) in '日一二三四五六'" :key="i" :value="i">{{ v }}</option>
        </select></label
      >
      <label v-if="mode === '每月'"
        >日期<select v-model="date">
          <option v-for="n in 31" :key="n" :value="n">{{ n }} 日</option>
          <option value="L">最后一天</option>
        </select></label
      >
      <label v-if="mode === '每 N 小时'"
        >从零点起每<select v-model="step">
          <option v-for="n in 23" :key="n" :value="n">{{ n }}</option></select
        >小时</label
      >
      <label v-else
        >时<select v-model="hour">
          <option v-for="n in 24" :key="n" :value="n - 1">{{ pad(n - 1) }}</option>
        </select></label
      >
      <label
        >分<select v-model="minute">
          <option v-for="n in 60" :key="n" :value="n - 1">{{ pad(n - 1) }}</option>
        </select></label
      >
    </template>
    <label>时区<input v-model.trim="zone" required /></label>
  </div>
  <p class="error" role="alert">{{ error }}</p>
  <div v-if="preview" role="status">
    <strong>{{ preview.description }} · {{ preview.zone }}</strong>
    <p class="mono">
      接下来{{ preview.next.length ? '' : '没有执行时间' }}
      <time v-for="n in preview.next" :key="n" :datetime="new Date(n).toISOString()">{{
        stamp(n, preview.zone)
      }}</time>
    </p>
  </div>
  <small class="loading" v-else-if="!error">正在预览时间…</small>
</template>
