<script setup lang="ts">
import { computed, ref } from 'vue'
import type { Series } from './api'
import { number, segments } from './metrics'
const props = defineProps<{ series: Series; now: number; hours: number; mini?: boolean }>()
const plot = computed(() => segments(props.series, props.now, props.hours, !!props.mini))
const cursor = ref<number>()
const position = ref<{ left: string; top: string }>()
function locate(event: Event) {
  const box = (event.currentTarget as SVGElement).getBoundingClientRect()
  if (props.mini) {
    position.value = {
      left: Math.max(4, Math.min(box.left - 90, window.innerWidth - 300)) + 'px',
      top: (box.top > 48 ? box.top - 36 : box.bottom + 4) + 'px',
    }
  }
  return box
}
function focus(event: FocusEvent) {
  locate(event)
  cursor.value = props.series.points.length - 1
}
const selected = computed(() =>
  cursor.value == null ? undefined : plot.value.points[cursor.value],
)
function hover(event: PointerEvent) {
  const box = locate(event)
  const x = ((event.clientX - box.left) * 400) / box.width
  let distance = Infinity
  plot.value.points.forEach((p, i) => {
    const d = Math.abs(x - p.x)
    if (d < distance) {
      distance = d
      cursor.value = i
    }
  })
}
function move(event: KeyboardEvent) {
  const end = plot.value.points.length - 1
  const n = cursor.value ?? end
  const index: Record<string, number> = { ArrowLeft: n - 1, ArrowRight: n + 1, Home: 0, End: end }
  if (Object.hasOwn(index, event.key)) {
    event.preventDefault()
    event.stopPropagation()
    cursor.value = Math.max(0, Math.min(end, index[event.key]))
  }
}
function stamp(t: number) {
  const date = new Date(t)
  return props.hours > 24
    ? date.toLocaleDateString('zh-CN', { month: 'numeric', day: 'numeric' })
    : date.toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit', hour12: false })
}
const readout = computed(() => {
  const p = selected.value
  return p
    ? new Date(p.t).toLocaleString() +
        ' · ' +
        number(p.v) +
        (p.v == null ? '' : ' ' + props.series.unit)
    : ''
})
</script>
<template>
  <span class="curve" :class="{ mini }">
    <span v-if="!mini" class="axis">
      <span>{{ number(plot.high) }}</span>
      <span>{{ number((plot.low + plot.high) / 2) }}</span>
      <span>{{ number(plot.low) }}</span>
    </span>
    <svg
      viewBox="0 0 400 100"
      preserveAspectRatio="none"
      tabindex="0"
      role="slider"
      :aria-label="series.title + '，左右方向键查看数据'"
      aria-valuemin="0"
      :aria-valuemax="series.points.length - 1"
      :aria-valuenow="cursor ?? series.points.length - 1"
      :aria-valuetext="readout"
      @pointermove="hover"
      @pointerleave="cursor = undefined"
      @keydown="move"
      @focus="focus"
      @blur="cursor = undefined"
    >
      <path v-if="!mini" class="grid" d="M0 4H400 M0 50H400 M0 96H400" />
      <path class="line" :d="plot.path" />
      <circle v-for="p in plot.dots" :key="p.t" :cx="p.x" :cy="p.y" :r="mini ? 7 : 2.5" />
      <template v-if="selected">
        <path :d="'M' + selected.x + ' 0v100'" class="cursor" />
        <circle v-if="selected.v != null" :cx="selected.x" :cy="selected.y" :r="mini ? 8 : 3" />
      </template>
    </svg>
    <span v-if="!mini" class="ticks">
      <span v-for="n in [4, 3, 2, 1]" :key="n">{{ stamp(now - n * hours * 900000) }}</span><span
        >现在</span
      >
    </span>
    <span v-if="plot.empty && !mini" class="empty">暂无有效数据</span>
    <span v-if="readout" class="reading" :style="position" role="status">{{ readout }}</span>
  </span>
</template>
<style scoped>
.curve {
  position: relative;
  display: grid;
  grid-template-columns: auto minmax(0, 1fr);
  column-gap: 8px;
  color: var(--muted);
  font: 13px var(--mono);
}
svg {
  width: 100%;
  height: 124px;
  overflow: visible;
  cursor: crosshair;
  color: var(--accent);
}
svg:focus-visible {
  outline: 2px solid var(--accent);
}
path {
  vector-effect: non-scaling-stroke;
  fill: none;
  stroke: currentColor;
}
.line {
  stroke-width: 1.7;
}
.grid {
  stroke: var(--line);
}
.cursor {
  stroke: var(--muted);
}
circle {
  fill: currentColor;
}
.axis,
.ticks {
  display: flex;
  justify-content: space-between;
}
.axis {
  flex-direction: column;
  text-align: right;
}
.ticks {
  grid-column: 2;
  margin-top: 4px;
}
.mini {
  display: inline-block;
  width: 78px;
  height: 19px;
}
.mini svg {
  height: 100%;
}
:global(.warn .mini svg) {
  color: var(--warn);
}
.empty,
.reading {
  position: absolute;
  pointer-events: none;
  background: var(--panel);
  padding: 4px;
  white-space: nowrap;
}
.empty {
  top: 40%;
  left: 36%;
}
.reading {
  top: 0;
  right: 0;
  color: var(--ink);
  z-index: 2;
  border: 1px solid var(--line);
}
.mini .reading {
  position: fixed;
  right: auto;
  max-width: min(292px, 96vw);
  white-space: normal;
  z-index: 10;
}
@media (max-width: 639px) {
  .mini {
    height: 44px;
  }
  .mini svg {
    padding-block: 9px;
  }
}
</style>
