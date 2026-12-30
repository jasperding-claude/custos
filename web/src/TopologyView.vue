<script setup lang="ts">
import { computed, nextTick, onMounted, ref, shallowRef, toRaw, watch } from 'vue'
import { useTab } from './workspace'
import type { Entry } from './api'
import './topology.css'
import {
  cell,
  edgesOf,
  freshId,
  isRoute,
  layout,
  lines as merge,
  mentions,
  nameOf,
  parents,
  pathTo,
  portList,
  problems,
  search,
  worst,
  type Edge,
  type Graph,
  type Node,
  type Points,
  type Status,
} from './topology'

const props = defineProps<{
  graph: Graph
  /** 可增删节点和连线，修改通过 update:graph 交给父组件。 */
  editable?: boolean
  /** 可勾选节点，通过 pick 事件取出。 */
  pickable?: boolean
  logs?: Entry[]
}>()
const emit = defineEmits<{
  'update:graph': [graph: Graph]
  pick: [ids: Set<string>]
}>()

const symbols: Record<Status, string> = {
  ok: '✓',
  unstable: '△',
  failed: '✕',
  unverified: '?',
}
const names: Record<Status, string> = {
  ok: '连通',
  unstable: '不稳定',
  failed: '不通',
  unverified: '未验证',
}
const kinds: Record<string, string> = {
  local: '本机',
  gateway: '网关',
  hop: '路由跳',
  host: '主机',
}
// 图数据只会整体替换，不会原地修改，取原始对象可避免大图的代理开销。
const graph = computed(() => toRaw(props.graph))
const byId = computed(() => new Map(graph.value.nodes.map((n) => [n.id, n])))
const lines = computed(() => merge(graph.value))
const from = computed(() => parents(graph.value))
const status = computed(() => {
  const groups = new Map<string, Edge[]>()
  for (const e of graph.value.edges) groups.set(e.target, [...(groups.get(e.target) ?? []), e])
  return new Map([...groups].map(([id, edges]) => [id, worst(edges)]))
})
const counts = computed(() =>
  (Object.keys(names) as Status[])
    .map((s) => ({
      s,
      n: graph.value.edges.filter((e) => e.status === s).length,
    }))
    .filter((c) => c.n),
)
const issues = computed(() => (props.editable ? problems(graph.value) : {}))

// ---- 查找、选择与高亮 ----
const tab = useTab()
// 仅结果页恢复筛选与节点位置，编辑器中的内容不进入标签。
const state = props.editable ? undefined : tab.graph
const text = ref(state?.text ?? ''),
  only = ref(state?.only ?? '')
const matches = computed(() => search(graph.value, { text: text.value, status: only.value }))
const selected = ref<string | undefined>(
    state?.node == null ? undefined : graph.value.nodes[state.node]?.id,
  ),
  opened = ref<string>(),
  picked = ref(new Set<string>())
const current = computed(() =>
  selected.value === undefined ? undefined : byId.value.get(selected.value),
)
const path = computed(() => (current.value ? pathTo(from.value, current.value.id) : []))
/** 需要突出显示的节点，undefined 表示全部正常显示。 */
const lit = computed(() => (current.value ? new Set(path.value) : matches.value))
const onPath = (source: string, target: string) => {
  const i = path.value.indexOf(target)
  return i > 0 && path.value[i - 1] === source
}
const related = computed(() => (current.value ? edgesOf(graph.value, current.value.id) : []))
function select(id: string | undefined, edge?: string) {
  selected.value = id
  opened.value = edge
}
function moveEdge(e: KeyboardEvent) {
  if (e.isComposing || !(e.target instanceof HTMLElement)) return
  const row = e.target.closest('tr')
  const next = e.key === 'ArrowDown' ? row?.nextElementSibling : row?.previousElementSibling
  const button = next?.querySelector('button')
  button?.focus()
  button?.click()
}
function toggle(id: string) {
  const next = new Set(picked.value)
  if (!next.delete(id)) next.add(id)
  picked.value = next
}
const pickMatches = () => {
  picked.value = new Set([...picked.value, ...(matches.value ?? [])])
}
const canPick = (n: Node) => props.pickable && n.kind !== 'local'
const evidence = computed(() => {
  const edge = graph.value.edges.find((e) => e.id === opened.value)
  if (!edge || !props.logs) return []
  const match = mentions(graph.value, edge)
  return props.logs.filter((l) => l.kind === 'log' && match(l.payload.message ?? '')).slice(-200)
})
const title = (id: string) => {
  const n = byId.value.get(id)
  return n ? nameOf(n) : id
}
const describe = (e: Edge) =>
  title(e.source) +
  ' → ' +
  title(e.target) +
  (isRoute(e) ? '（链路）' : ':' + e.port + (e.service ? ' ' + e.service : ''))
function numbers(e: Edge) {
  const m = e.metrics ?? {}
  const show = (label: string, v: unknown, unit: string) =>
    v == null ? '' : label + ' ' + String(v) + unit
  return [
    show('平均', m.avg_ms, ' 毫秒'),
    show('P95', m.p95_ms, ' 毫秒'),
    show('抖动', m.jitter_ms, ' 毫秒'),
    show('丢失', m.loss_percent, '%'),
    show('上行', m.up_mbps, ' Mbit/s'),
    show('下行', m.down_mbps, ' Mbit/s'),
  ]
    .filter(Boolean)
    .join('，')
}

// ---- 画布 ----
const narrow = globalThis.matchMedia?.('(max-width: 640px)').matches ?? false
const list = ref(state?.list ?? narrow)
if (!props.editable)
  watch([text, only, selected, list], () => {
    tab.graph = {
      text: text.value,
      only: only.value,
      node: selected.value
        ? graph.value.nodes.findIndex((n) => n.id === selected.value)
        : undefined,
      list: list.value,
    }
  })
const svg = ref<SVGSVGElement>(),
  scene = ref<SVGGElement>()
const points = shallowRef<Points>(new Map())
const view = { x: 0, y: 0, k: 1 }
// 平移缩放只改变换属性，不触发重新渲染，节点很多时仍然流畅。
function apply() {
  scene.value?.setAttribute('transform', `translate(${view.x} ${view.y}) scale(${view.k})`)
  svg.value?.classList.toggle('far', view.k < 0.4)
}
function size() {
  const box = svg.value?.getBoundingClientRect()
  return { width: box?.width || 900, height: box?.height || 460 }
}
function fit() {
  const all = [...points.value.values()]
  if (!all.length) return
  const xs = all.map((p) => p.x),
    ys = all.map((p) => p.y)
  const min = (v: number[]) => v.reduce((a, b) => Math.min(a, b))
  const max = (v: number[]) => v.reduce((a, b) => Math.max(a, b))
  const [left, top] = [min(xs) - 24, min(ys) - 24]
  const w = max(xs) + cell.width + 24 - left,
    h = max(ys) + cell.height + 24 - top
  const { width, height } = size()
  view.k = Math.min(1, width / w, height / h)
  view.x = (width - w * view.k) / 2 - left * view.k
  view.y = (height - h * view.k) / 2 - top * view.k
  apply()
}
function zoom(factor: number, x = size().width / 2, y = size().height / 2) {
  const k = Math.min(2.5, Math.max(0.04, view.k * factor))
  view.x = x - ((x - view.x) * k) / view.k
  view.y = y - ((y - view.y) * k) / view.k
  view.k = k
  apply()
}
function local(e: { clientX: number; clientY: number }) {
  const box = svg.value!.getBoundingClientRect()
  return [e.clientX - box.left, e.clientY - box.top] as const
}
// 未按修饰键的滚轮留给页面滚动。触控板双指缩放在多数浏览器中带有 ctrlKey。
function wheel(e: WheelEvent) {
  if (!e.ctrlKey && !e.metaKey) return
  e.preventDefault()
  zoom(Math.exp(-e.deltaY * 0.004), ...local(e))
}
// WebKit（macOS 桌面端）的双指缩放使用专有事件。
let pinch = 1
function gesture(e: Event) {
  e.preventDefault()
  const { scale, clientX, clientY } = e as Event & {
    scale: number
    clientX: number
    clientY: number
  }
  if (e.type === 'gesturechange') zoom(scale / pinch, ...local({ clientX, clientY }))
  pinch = scale
}

let drag:
  { id?: string; line?: number; x: number; y: number; moved: boolean; multi: boolean } | undefined
function down(e: PointerEvent) {
  if (e.button) return
  const target = e.target as Element
  const line = target.closest('[data-line]')?.getAttribute('data-line')
  drag = {
    id: target.closest('[data-node]')?.getAttribute('data-node') ?? undefined,
    line: line == null ? undefined : Number(line),
    x: e.clientX,
    y: e.clientY,
    moved: false,
    multi: e.shiftKey || e.metaKey || e.ctrlKey,
  }
  svg.value?.setPointerCapture?.(e.pointerId)
}
function move(e: PointerEvent) {
  if (!drag) return
  const dx = e.clientX - drag.x,
    dy = e.clientY - drag.y
  if (!drag.moved && Math.hypot(dx, dy) < 4) return
  drag.moved = true
  drag.x = e.clientX
  drag.y = e.clientY
  const at = drag.id === undefined ? undefined : points.value.get(drag.id)
  if (at) {
    const next = new Map(points.value)
    next.set(drag.id!, { x: at.x + dx / view.k, y: at.y + dy / view.k })
    points.value = next
  } else {
    view.x += dx
    view.y += dy
    apply()
  }
}
function up() {
  const d = drag
  drag = undefined
  if (!d) return
  if (d.moved) {
    // 一次写入全部坐标，之后增加节点时其余节点不会移动。
    if (d.id !== undefined && props.editable)
      change({
        ...graph.value,
        nodes: graph.value.nodes.map((n) => {
          const p = points.value.get(n.id)!
          return { ...n, x: Math.round(p.x), y: Math.round(p.y) }
        }),
      })
    return
  }
  const node = d.id === undefined ? undefined : byId.value.get(d.id)
  if (node && d.multi && canPick(node)) toggle(node.id)
  else if (node) select(node.id)
  else if (d.line !== undefined) {
    const line = lines.value[d.line]
    select(line.target, line.edges[0].id)
  } else select(undefined)
}
function curve(source: string, target: string) {
  const a = points.value.get(source)!,
    b = points.value.get(target)!
  const forward = b.x >= a.x
  const x1 = a.x + (forward ? cell.width : 0),
    x2 = b.x + (forward ? 0 : cell.width)
  const y1 = a.y + cell.height / 2,
    y2 = b.y + cell.height / 2
  const bend = Math.max(30, Math.abs(x2 - x1) / 2) * (forward ? 1 : -1)
  return {
    d: `M${x1} ${y1}C${x1 + bend} ${y1} ${x2 - bend} ${y2} ${x2} ${y2}`,
    x: (x1 + x2) / 2,
    y: (y1 + y2) / 2,
  }
}
const cut = (s: string, n: number) => (s.length > n ? s.slice(0, n - 1) + '…' : s)
const subtitle = (n: Node) => {
  const extra = n.ports?.length ? ` · ${n.ports.length} 个端口` : ''
  const address = n.address && n.address !== nameOf(n) ? n.address : ''
  const kind = kinds[n.kind ?? ''] ?? ''
  return (address || (kind === nameOf(n) ? '' : kind)) + extra
}

let sent: Graph | undefined
watch(
  graph,
  (g, old) => {
    points.value = layout(g)
    if (selected.value !== undefined && !byId.value.has(selected.value)) select(undefined)
    // 自己发出的修改不改变视野；载入其他内容时重新适应窗口。
    if (old && g !== sent) {
      picked.value = new Set()
      void nextTick(fit)
    }
  },
  { immediate: true },
)
watch(list, () => void nextTick(fit))
onMounted(fit)

// ---- 编辑 ----
function change(next: Graph) {
  sent = next
  emit('update:graph', next)
}
const patchNode = (id: string, fields: Partial<Node>) =>
  change({
    ...graph.value,
    nodes: graph.value.nodes.map((n) => (n.id === id ? { ...n, ...fields } : n)),
  })
function patchPort(e: Edge, value: string) {
  const { port: _, protocol: __, ...rest } = e
  const port = value.trim()
  change({
    ...graph.value,
    edges: graph.value.edges.map((x) =>
      x.id === e.id
        ? port
          ? { ...rest, protocol: 'tcp', port: Number(port) }
          : { ...rest, protocol: 'route' }
        : x,
    ),
  })
}
/** 端口和最低要求都留空时不测试带宽。 */
function patchBandwidth(e: Edge, key: 'port' | 'min_mbps', value: string) {
  const next = { ...e.bandwidth }
  if (value.trim()) next[key] = Number(value)
  else delete next[key]
  const { bandwidth: _, ...rest } = e
  change({
    ...graph.value,
    edges: graph.value.edges.map((x) =>
      x.id === e.id ? (Object.keys(next).length ? { ...rest, bandwidth: next } : rest) : x,
    ),
  })
}
function removeNode(id: string) {
  change({
    ...graph.value,
    nodes: graph.value.nodes.filter((n) => n.id !== id),
    edges: graph.value.edges.filter((e) => e.source !== id && e.target !== id),
  })
}
const removeEdge = (id: string) =>
  change({
    ...graph.value,
    edges: graph.value.edges.filter((e) => e.id !== id),
  })
function connect(edges: Edge[], source: string, target: string, ports: number[]) {
  const next = [...edges]
  for (const port of ports.length ? ports : [undefined])
    if (
      !next.some(
        (e) => e.source === source && e.target === target && (e.port ?? undefined) === port,
      )
    )
      next.push({
        id: freshId(next, 'e'),
        source,
        target,
        ...(port ? { protocol: 'tcp', port } : { protocol: 'route' }),
      })
  return next
}
const draft = ref({ label: '', address: '', ports: '' }),
  wrong = ref('')
async function add() {
  const { label, address } = draft.value
  const ports = portList(draft.value.ports)
  wrong.value = !address.trim() ? '请填写地址' : !ports ? '端口须为 1 至 65535，多个用逗号分隔' : ''
  if (wrong.value) return
  const id = freshId(graph.value.nodes, 'n')
  const node: Node = {
    id,
    label: label.trim() || address.trim(),
    address: address.trim(),
    kind: 'host',
  }
  const me = graph.value.nodes.find((n) => n.kind === 'local')
  change({
    ...graph.value,
    nodes: [...graph.value.nodes, node],
    edges: me ? connect(graph.value.edges, me.id, id, ports!) : graph.value.edges,
  })
  draft.value = { label: '', address: '', ports: '' }
  await nextTick()
  select(id)
  fit()
}
const link = ref({ target: '', ports: '' }),
  linkError = ref('')
watch(selected, () => {
  link.value = { target: '', ports: '' }
  linkError.value = ''
})
function join() {
  const ports = portList(link.value.ports)
  linkError.value = !link.value.target
    ? '请选择目标'
    : !ports
      ? '端口须为 1 至 65535，多个用逗号分隔'
      : ''
  if (linkError.value || !current.value) return
  change({
    ...graph.value,
    edges: connect(graph.value.edges, current.value.id, link.value.target, ports!),
  })
  link.value = { target: '', ports: '' }
}
async function arrange() {
  change({
    ...graph.value,
    nodes: graph.value.nodes.map(({ x: _, y: __, ...n }) => n),
  })
  await nextTick()
  fit()
}
function relayout() {
  points.value = layout(graph.value, false)
  fit()
}
// 组件可能位于表单中，回车不应提交表单。
function enter(e: KeyboardEvent) {
  if (e.target instanceof HTMLInputElement) e.preventDefault()
}
const value = (e: Event) => (e.target as HTMLInputElement).value
</script>
<template>
  <div class="topology" @keydown.enter="enter">
    <div class="tools">
      <input
        v-model="text"
        type="search"
        aria-label="查找节点"
        placeholder="按 IP、端口、服务名查找"
      />
      <select v-model="only" aria-label="按状态筛选">
        <option value="">全部状态</option>
        <option v-for="(name, s) in names" :key="s" :value="s">{{ symbols[s] }} {{ name }}</option>
      </select>
      <button type="button" @click="list = !list">
        {{ list ? '显示图形' : '显示列表' }}
      </button>
      <template v-if="!list">
        <button type="button" aria-label="缩小" @click="zoom(0.8)">－</button>
        <button type="button" aria-label="放大" @click="zoom(1.25)">＋</button>
        <button type="button" @click="fit">适应窗口</button>
        <button type="button" @click="editable ? arrange() : relayout()">自动排列</button>
      </template>
    </div>
    <p class="legend">
      <span>{{ graph.nodes.length }} 个节点</span>
      <span v-if="matches">找到 {{ matches.size }} 个</span>
      <span v-for="c in counts" :key="c.s" :data-status="c.s"
        >{{ symbols[c.s] }} {{ names[c.s] }} {{ c.n }}</span
      >
    </p>
    <div v-if="editable" class="tools add">
      <input
        v-model="draft.label"
        aria-label="新节点名称"
        placeholder="名称（可选）"
        maxlength="100"
        @keydown.enter.prevent="add"
      />
      <input
        v-model="draft.address"
        aria-label="新节点地址"
        placeholder="IP 或域名"
        maxlength="253"
        @keydown.enter.prevent="add"
      />
      <input
        v-model="draft.ports"
        aria-label="新节点端口"
        placeholder="端口，如 22,5432"
        @keydown.enter.prevent="add"
      />
      <button type="button" @click="add">添加目标</button>
      <span v-if="wrong" class="error" role="alert">{{ wrong }}</span>
    </div>
    <p v-if="issues['']" class="muted">{{ issues[''] }}</p>

    <div :class="{ network: !editable && !list }">
      <div>
        <ul v-if="list" class="nodes">
          <template v-for="n in graph.nodes" :key="n.id">
            <li v-if="!matches || matches.has(n.id)">
              <input
                v-if="canPick(n)"
                type="checkbox"
                :aria-label="'选取 ' + nameOf(n)"
                :checked="picked.has(n.id)"
                @change="toggle(n.id)"
              />
              <button
                type="button"
                :aria-pressed="selected === n.id"
                @click="select(selected === n.id ? undefined : n.id)"
              >
                <strong>{{ nameOf(n) }}</strong> <small>{{ subtitle(n) }}</small>
                <span v-if="status.get(n.id)" :data-status="status.get(n.id)"
                  >{{ symbols[status.get(n.id)!] }} {{ names[status.get(n.id)!] }}</span
                >
              </button>
            </li>
          </template>
        </ul>
        <svg
          v-else
          ref="svg"
          class="canvas"
          aria-label="网络图，可切换为列表查看"
          @wheel="wheel"
          @gesturestart="gesture"
          @gesturechange="gesture"
          @pointerdown="down"
          @pointermove="move"
          @pointerup="up"
          @pointercancel="drag = undefined"
        >
          <g ref="scene">
            <g
              v-for="(l, i) in lines"
              :key="l.id"
              v-memo="[l, points.get(l.source), points.get(l.target), lit, path]"
              :data-line="i"
              :data-status="l.status"
              :class="{
                line: true,
                dim: lit && !(lit.has(l.source) && lit.has(l.target)),
                strong: onPath(l.source, l.target),
              }"
            >
              <path class="hit" :d="curve(l.source, l.target).d" />
              <path :d="curve(l.source, l.target).d" />
              <text
                v-if="l.label || l.status"
                :x="curve(l.source, l.target).x"
                :y="curve(l.source, l.target).y - 6"
              >
                {{ l.status ? symbols[l.status] : '' }} {{ l.label }}
              </text>
            </g>
            <g
              v-for="n in graph.nodes"
              :key="n.id"
              v-memo="[n, points.get(n.id), lit, selected === n.id, picked.has(n.id), issues[n.id]]"
              :data-node="n.id"
              :transform="`translate(${points.get(n.id)?.x ?? 0} ${points.get(n.id)?.y ?? 0})`"
              :class="{
                node: true,
                me: n.kind === 'local',
                dim: lit && !lit.has(n.id),
                on: selected === n.id,
                picked: picked.has(n.id),
                bad: issues[n.id],
              }"
            >
              <title>{{ nameOf(n) }} {{ n.address }}</title>
              <rect :width="cell.width" :height="cell.height" rx="4" />
              <text x="12" y="27" class="name">
                {{ picked.has(n.id) ? '☑ ' : '' }}{{ cut(nameOf(n), 20) }}
              </text>
              <text x="12" y="48" class="sub">{{ cut(subtitle(n), 26) }}</text>
              <text
                v-if="status.get(n.id)"
                :x="cell.width - 12"
                y="27"
                class="mark"
                :data-status="status.get(n.id)"
              >
                {{ symbols[status.get(n.id)!] }}
              </text>
            </g>
          </g>
        </svg>
        <small v-if="!list"
          >拖动空白处平移，按住 ⌘ 或 Ctrl 滚动缩放，点击节点或连线查看详情{{
            pickable ? '，按住 Shift 点击可选取多个节点' : ''
          }}</small
        >

        <div v-if="props.pickable" class="tools">
          <button v-if="matches?.size" type="button" @click="pickMatches">
            选取找到的 {{ matches.size }} 个
          </button>
          <template v-if="picked.size">
            <button type="button" class="primary" @click="emit('pick', picked)">
              用所选 {{ picked.size }} 个节点创建网络图
            </button>
            <button type="button" @click="picked = new Set()">清空选取</button>
          </template>
        </div>
      </div>
      <div class="inspector">
        <div
          v-if="!editable && !list && graph.edges.length"
          class="edge-table"
          @keydown.down.prevent="moveEdge"
          @keydown.up.prevent="moveEdge"
        >
          <table>
            <thead>
              <tr>
                <th>目标</th>
                <th>地址</th>
                <th>结果</th>
                <th>延迟</th>
                <th>丢失</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="edge in graph.edges"
                :key="edge.id"
                :aria-selected="selected === edge.target && (!opened || opened === edge.id)"
                @click="select(edge.target, edge.id)"
                @contextmenu.prevent="select(edge.target, edge.id)"
              >
                <td>
                  <button type="button" @click.stop="select(edge.target, edge.id)">
                    {{ title(edge.target) }}
                  </button>
                </td>
                <td data-label="地址">
                  {{ byId.get(edge.target)?.address ?? '—' }}{{ edge.port ? ':' + edge.port : '' }}
                </td>
                <td data-label="结果" :data-status="edge.status">
                  {{ edge.status ? names[edge.status] : '—' }}
                </td>
                <td data-label="延迟">
                  {{ edge.metrics?.avg_ms != null ? edge.metrics.avg_ms + ' ms' : '—' }}
                </td>
                <td data-label="丢失">
                  {{ edge.metrics?.loss_percent != null ? edge.metrics.loss_percent + '%' : '—' }}
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <section v-if="current" class="detail">
          <div class="spread">
            <h3>{{ nameOf(current) }}</h3>
            <span class="tools">
              <button v-if="canPick(current)" type="button" @click="toggle(current.id)">
                {{ picked.has(current.id) ? '取消选取' : '选取' }}
              </button>
              <button v-if="editable" type="button" @click="removeNode(current.id)">
                删除节点
              </button>
              <button type="button" aria-label="关闭详情" @click="select(undefined)">✕</button>
            </span>
          </div>
          <div v-if="editable" class="tools">
            <label
              >名称<input
                :value="current.label"
                maxlength="100"
                @change="patchNode(current.id, { label: value($event).trim() })"
            /></label>
            <label
              >地址<input
                :value="current.address"
                maxlength="253"
                @change="patchNode(current.id, { address: value($event).trim() })"
            /></label>
            <label
              >类型<select
                :value="current.kind ?? 'host'"
                @change="patchNode(current.id, { kind: value($event) })"
              >
                <option v-for="(name, k) in kinds" :key="k" :value="k">
                  {{ name }}
                </option>
              </select></label
            >
            <span v-if="issues[current.id]" class="error">{{ issues[current.id] }}</span>
          </div>
          <p v-else>
            {{ kinds[current.kind ?? ''] ?? '' }}
            {{ current.address !== nameOf(current) ? current.address : '' }}
            <template v-if="current.evidence">· 判断存活的依据：{{ current.evidence }}</template>
          </p>
          <p v-if="path.length > 1" class="route">链路：{{ path.map(title).join(' → ') }}</p>
          <p v-if="current.kind === 'local' && current.ports?.length">
            开放端口：{{
              current.ports.map((p) => p.port + (p.service ? ' ' + p.service : '')).join('、')
            }}
          </p>
          <ul class="edges">
            <li v-for="e in related" :key="e.id">
              <button
                type="button"
                :aria-expanded="opened === e.id"
                @click="opened = opened === e.id ? undefined : e.id"
              >
                <span>{{ describe(e) }}</span>
                <span v-if="e.status" :data-status="e.status"
                  >{{ symbols[e.status] }} {{ names[e.status] }}</span
                >
              </button>
              <small v-if="numbers(e) || e.message">{{ numbers(e) }} {{ e.message }}</small>
              <div v-if="editable" class="tools">
                <label
                  >端口<input
                    :value="e.port"
                    inputmode="numeric"
                    placeholder="留空只检查 ICMP"
                    @change="patchPort(e, value($event))"
                /></label>
                <button type="button" @click="removeEdge(e.id)">删除连线</button>
                <span v-if="issues[e.id]" class="error">{{ issues[e.id] }}</span>
              </div>
              <div v-if="editable && (opened === e.id || e.bandwidth)" class="tools">
                <label
                  >最低带宽<input
                    :value="e.bandwidth?.min_mbps"
                    inputmode="decimal"
                    placeholder="Mbit/s，留空不测"
                    @change="patchBandwidth(e, 'min_mbps', value($event))"
                /></label>
                <label
                  >iperf3 端口<input
                    :value="e.bandwidth?.port"
                    inputmode="numeric"
                    placeholder="默认 5201"
                    @change="patchBandwidth(e, 'port', value($event))"
                /></label>
                <small>需要对端运行 iperf3 -s，本机安装 iperf3；会占用链路</small>
              </div>
              <template v-if="opened === e.id && logs">
                <pre v-if="evidence.length">{{
                  evidence.map((l) => l.payload.message).join('\n')
                }}</pre>
                <small v-else>最近的日志中没有这条连线的记录</small>
              </template>
            </li>
          </ul>
          <div v-if="editable" class="tools">
            <select v-model="link.target" aria-label="连接到">
              <option value="">从此节点连接到…</option>
              <template v-for="n in graph.nodes" :key="n.id">
                <option v-if="n.id !== current.id" :value="n.id">
                  {{ nameOf(n) }}
                </option>
              </template>
            </select>
            <input
              v-model="link.ports"
              aria-label="连线端口"
              placeholder="端口，如 22,5432"
              @keydown.enter.prevent="join"
            />
            <button type="button" @click="join">添加连线</button>
            <span v-if="linkError" class="error" role="alert">{{ linkError }}</span>
          </div>
          <small v-if="editable && current.kind !== 'local'"
            >只有从本机出发的连线能够验证，其他连线须在源端机器上运行 Custos。</small
          >
        </section>
      </div>
    </div>
  </div>
</template>
