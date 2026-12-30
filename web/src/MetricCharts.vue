<script setup lang="ts">
import { computed, ref } from 'vue'
import type { Saved, Series } from './api'
import { number, useHistory } from './metrics'
import Curve from './Curve.vue'
const props = defineProps<{ connection: Saved; paused: boolean; live: Record<string, unknown>[] }>()
const hours = ref(24)
const ranges = [
  { hours: 1, label: '1 小时' },
  { hours: 24, label: '24 小时' },
  { hours: 168, label: '7 天' },
]
const target = computed(() => [props.connection])
const latest = useHistory(
  target,
  () => 1,
  () => props.paused,
)
const past = useHistory(
  computed(() => (hours.value === 1 ? [] : target.value)),
  () => hours.value,
  () => props.paused,
)
const recent = computed(() => latest.data.value[props.connection.id])
const history = computed(() =>
  hours.value === 1 ? recent.value : past.data.value[props.connection.id],
)
const selected = ref('')
const charts = computed(() => {
  const series = history.value?.series ?? []
  const first = series.find((s) => s.id === selected.value) ?? series[0]
  return first ? [first, ...series.filter((s) => s !== first)].slice(0, 2) : []
})
function current(s: Series) {
  const value = props.live.find((m) => m.title === s.title)?.value
  return typeof value === 'number' ? value : s.points.at(-1)?.[1]
}
</script>
<template>
  <div v-if="recent?.series.length" class="metrics strip">
    <div
      v-for="s in recent.series"
      :key="s.id"
      :class="{ warn: s.max && Number(current(s)) > 0.8 * s.max }"
    >
      <button :aria-pressed="s.id === charts[0]?.id" @click="selected = s.id">
        <small>{{ s.title }}</small>
        <strong>{{ number(current(s)) }}</strong>
        <small v-if="current(s) != null">{{ s.max ? '/ ' + number(s.max) : s.unit }}</small>
      </button>
      <Curve :series="s" :now="recent.now" :hours="1" mini />
    </div>
  </div>
  <p v-if="recent?.auth_failed" class="warn">认证失败，测试连接成功或重新保存后恢复采集。</p>
  <p v-else-if="recent?.waiting_unlock" class="muted">等待解锁凭据：执行一次连接测试后开始采集</p>
  <p v-else-if="recent?.failed" class="warn">采集失败，显示历史数据。请检查连接。</p>
  <p
    v-else-if="latest.errors.value[connection.id] || past.errors.value[connection.id]"
    class="error"
  >
    指标不可用，请刷新重试。
  </p>
  <p v-else-if="recent && !recent.series.length" class="muted">
    暂无指标，等待首次采集（每 30 秒一次）。
  </p>
  <div v-if="recent?.series.length || history?.series.length" class="tools ranges">
    <small
      >指标趋势 · {{ recent?.series.length ? '选择上方指标查看详情' : '每 30 秒采集一次' }}</small
    >
    <button
      v-for="range in ranges"
      :key="range.hours"
      :aria-pressed="hours === range.hours"
      @click="hours = range.hours"
    >
      {{ range.label }}
    </button>
  </div>
  <div class="plots" v-if="history && charts.length">
    <section v-for="s in charts" :key="s.id">
      <div class="spread">
        <b>{{ s.title }} · {{ s.unit }}</b>
        <span class="mono">{{ number(s.points.at(-1)?.[1]) }}</span>
      </div>
      <Curve :series="s" :now="history.now" :hours="hours" />
    </section>
  </div>
</template>
<style scoped>
.strip {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(min(190px, 100%), 1fr));
}
.strip > div {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.strip button {
  display: block;
  text-align: left;
  padding: 0;
  border: 0;
  background: transparent;
  color: inherit;
}
.strip button:hover small:first-child,
.strip button[aria-pressed='true'] small:first-child {
  color: var(--accent);
}
.strip strong {
  font-size: 19px;
}
.ranges {
  margin: 10px 14px;
  flex-wrap: wrap;
}
.ranges small {
  margin-right: auto;
}
.ranges [aria-pressed='true'] {
  background: var(--select);
  border-color: var(--accent);
}
.plots {
  margin: 0 14px;
  display: grid;
  gap: 12px;
  grid-template-columns: repeat(auto-fit, minmax(min(370px, 100%), 1fr));
}
.plots section {
  min-width: 0;
  background: var(--panel);
  border: 1px solid var(--line);
  padding: 10px 12px;
}
.spread {
  margin-bottom: 10px;
}
@media (max-width: 639px) {
  .strip {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  .ranges small {
    flex-basis: 100%;
  }
  .ranges button {
    flex: 1;
  }
  .strip > div {
    gap: 0;
  }
  .strip button {
    min-height: 44px;
  }
  .strip :deep(.mini) {
    width: 60px;
  }
}
</style>
