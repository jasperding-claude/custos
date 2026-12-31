export type Status = 'ok' | 'unstable' | 'failed' | 'unverified'
export interface Metrics {
  loss_percent?: number
  avg_ms?: number
  p95_ms?: number
  jitter_ms?: number
  up_mbps?: number
  down_mbps?: number
}
export interface Node {
  id: string
  label?: string
  address?: string | null
  kind?: string
  evidence?: string
  ports?: { port: number; service?: string | null }[]
  x?: number
  y?: number
}
export interface Edge {
  id: string
  source: string
  target: string
  protocol?: string
  port?: number | null
  service?: string | null
  status?: Status
  message?: string
  metrics?: Metrics
  bandwidth?: { port?: number; min_mbps?: number } | null
}
export interface Graph {
  nodes: Node[]
  edges: Edge[]
  summary?: { notes?: string[] }
}

const object = (v: unknown): v is Record<string, unknown> =>
  !!v && typeof v === 'object' && !Array.isArray(v)

export function isGraph(v: unknown): v is Graph {
  if (!object(v) || !Array.isArray(v.nodes) || !Array.isArray(v.edges)) return false
  const ids = new Set<string>()
  for (const n of v.nodes) {
    if (!object(n) || typeof n.id !== 'string' || ids.has(n.id)) return false
    ids.add(n.id)
  }
  return v.edges.every(
    (e) =>
      object(e) &&
      typeof e.id === 'string' &&
      ids.has(e.source as string) &&
      ids.has(e.target as string),
  )
}

export const nameOf = (n: Node) => n.label || n.address || n.id
export const isRoute = (e: Edge) => e.protocol === 'route' || !e.port

const order = new Intl.Collator('en', { numeric: true })
const compare = (a: Node, b: Node) => order.compare(nameOf(a), nameOf(b))

export function parents(graph: Graph) {
  const from = new Map<string, string | undefined>()
  for (const n of graph.nodes) if (n.kind === 'local') from.set(n.id, undefined)
  if (!from.size && graph.nodes[0]) from.set(graph.nodes[0].id, undefined)
  const walk = (edges: Edge[]) => {
    const next = new Map<string, string[]>()
    for (const e of edges) next.set(e.source, [...(next.get(e.source) ?? []), e.target])
    const queue = [...from.keys()]
    for (let i = 0; i < queue.length; i++)
      for (const id of next.get(queue[i]) ?? [])
        if (!from.has(id)) {
          from.set(id, queue[i])
          queue.push(id)
        }
  }
  walk(graph.edges.filter(isRoute))
  walk(graph.edges)
  return from
}

export function pathTo(from: Map<string, string | undefined>, id: string) {
  const path = [id]
  for (let at = from.get(id); at !== undefined; at = from.get(at)) path.push(at)
  return path.reverse()
}

export const cell = { width: 190, height: 64, gapX: 90, gapY: 22 }
const perColumn = 24
export type Points = Map<string, { x: number; y: number }>

export function layout(graph: Graph, fixed = true): Points {
  const from = parents(graph)
  const layers: Node[][] = []
  const loose: Node[] = []
  for (const n of graph.nodes) {
    if (!from.has(n.id)) loose.push(n)
    else (layers[pathTo(from, n.id).length - 1] ??= []).push(n)
  }
  if (loose.length) layers.push(loose)
  const points: Points = new Map()
  const rank = new Map<string, number>()
  let x = 0
  for (const layer of layers) {
    const above = (n: Node) => rank.get(from.get(n.id) ?? '') ?? 0
    layer.sort((a, b) => above(a) - above(b) || compare(a, b))
    layer.forEach((n, i) => rank.set(n.id, i))
    const columns = Math.ceil(layer.length / perColumn)
    const rows = Math.ceil(layer.length / columns)
    layer.forEach((n, i) => {
      const count = Math.min(rows, layer.length - Math.floor(i / rows) * rows)
      points.set(n.id, {
        x: x + Math.floor(i / rows) * (cell.width + 24),
        y: ((i % rows) - (count - 1) / 2) * (cell.height + cell.gapY),
      })
    })
    x += columns * (cell.width + 24) - 24 + cell.gapX
  }
  if (fixed)
    for (const n of graph.nodes) {
      const [px, py] = [Number(n.x), Number(n.y)]
      if (n.x != null && n.y != null && isFinite(px) && isFinite(py))
        points.set(n.id, { x: px, y: py })
    }
  if (fixed && graph.nodes.some((n) => n.x != null)) {
    const placed = graph.nodes.filter((n) => n.x != null && n.y != null)
    for (const n of graph.nodes) {
      if (n.x != null && n.y != null) continue
      const at = points.get(n.id)!
      const hit = () =>
        placed.some((o) => {
          const p = points.get(o.id)!
          return Math.abs(p.x - at.x) < cell.width && Math.abs(p.y - at.y) < cell.height + 8
        })
      while (hit()) at.y += cell.height + cell.gapY
      placed.push(n)
    }
  }
  return points
}

const severity = ['failed', 'unstable', 'unverified', 'ok'] as const
export function worst(edges: Edge[]): Status | undefined {
  return severity.find((s) => edges.some((e) => e.status === s))
}

export interface Line {
  id: string
  source: string
  target: string
  edges: Edge[]
  status?: Status
  label: string
}
export function lines(graph: Graph): Line[] {
  const routed = new Set(graph.edges.filter(isRoute).map((e) => e.target))
  const groups = new Map<string, Edge[]>()
  for (const e of graph.edges) {
    const key = JSON.stringify([e.source, e.target])
    groups.set(key, [...(groups.get(key) ?? []), e])
  }
  const result: Line[] = []
  for (const [id, edges] of groups) {
    if (!edges.some(isRoute) && routed.has(edges[0].target)) continue
    const ports = edges.filter((e) => !isRoute(e))
    result.push({
      id,
      source: edges[0].source,
      target: edges[0].target,
      edges,
      status: worst(edges),
      label: ports.length > 2 ? ports.length + ' 个端口' : ports.map((e) => e.port).join('、'),
    })
  }
  return result
}

export const edgesOf = (graph: Graph, id: string) =>
  graph.edges.filter((e) => e.source === id || e.target === id)

export interface Query {
  text: string
  status: string
}
export function search(graph: Graph, query: Query): Set<string> | undefined {
  const words = query.text.trim().toLowerCase().split(/\s+/).filter(Boolean)
  if (!words.length && !query.status) return
  const targets = new Map<string, Edge[]>()
  for (const e of graph.edges) targets.set(e.target, [...(targets.get(e.target) ?? []), e])
  const found = new Set<string>()
  for (const n of graph.nodes) {
    const edges = targets.get(n.id) ?? []
    if (query.status && !edges.some((e) => e.status === query.status)) continue
    const ports = [...edges, ...(n.ports ?? [])].filter((p) => p.port)
    const text = [n.id, n.label, n.address, ...ports.map((p) => p.service)]
      .filter(Boolean)
      .join('\n')
      .toLowerCase()
    if (words.every((w) => text.includes(w) || ports.some((p) => String(p.port) === w)))
      found.add(n.id)
  }
  return found
}

export function extract(graph: Graph, picked: Set<string>): Graph {
  const local = graph.nodes.find((n) => n.kind === 'local')
  const keep = (n: Node) => picked.has(n.id) && n.id !== local?.id
  const nodes = graph.nodes.filter(keep).map((n) => ({
    id: n.id,
    label: nameOf(n),
    ...(n.address ? { address: n.address } : {}),
    kind: n.kind ?? 'host',
  }))
  const edges: Edge[] = []
  const add = (e: Edge) =>
    edges.push({
      id: e.id,
      source: e.source,
      target: e.target,
      ...(isRoute(e) ? { protocol: 'route' } : { protocol: 'tcp', port: e.port }),
    })
  const inside = new Set([...nodes.map((n) => n.id), local?.id])
  const has = (e: Edge) => inside.has(e.source) && inside.has(e.target)
  graph.edges.filter((e) => !isRoute(e) && has(e)).forEach(add)
  if (local)
    for (const n of nodes)
      if (n.address && !edges.some((e) => e.target === n.id))
        add({ id: 'check:' + n.id, source: local.id, target: n.id })
  return {
    nodes: [...(local ? [{ id: local.id, label: nameOf(local), kind: 'local' }] : []), ...nodes],
    edges,
  }
}

export function portList(text: string) {
  const parts = text.split(/[,，\s]+/).filter(Boolean)
  const ports = parts.map(Number)
  if (ports.some((p) => !Number.isInteger(p) || p < 1 || p > 65535)) return
  return [...new Set(ports)]
}

export function freshId(used: { id: string }[], prefix: string) {
  const ids = new Set(used.map((x) => x.id))
  let n = used.length + 1
  while (ids.has(prefix + n)) n++
  return prefix + n
}

export function problems(graph: Graph): Record<string, string> {
  const result: Record<string, string> = {}
  const nodes = new Map(graph.nodes.map((n) => [n.id, n]))
  if (!graph.nodes.some((n) => n.kind === 'local'))
    result[''] = '请把一个节点设为本机，只有从本机出发的连线能够验证'
  else if (!graph.edges.length) result[''] = '请至少添加一条连线'
  for (const e of graph.edges) {
    const port = Number(e.port)
    if (e.port != null && !(Number.isInteger(port) && port >= 1 && port <= 65535))
      result[e.id] = '端口须为 1 至 65535'
    if (e.bandwidth) {
      const { port: at = 5201, min_mbps: min = 1 } = e.bandwidth
      if (!(Number.isInteger(at) && at >= 1 && at <= 65535 && min >= 0.1))
        result[e.id] = '带宽测试的端口或最低要求无效'
    }
    const target = nodes.get(e.target)
    if (nodes.get(e.source)?.kind === 'local' && !target?.address) result[e.target] = '请填写地址'
  }
  return result
}

export function mentions(graph: Graph, e: Edge) {
  const target = graph.nodes.find((n) => n.id === e.target)
  const names = target ? [target.address, nameOf(target)] : []
  return (message: string) =>
    names.some((name) => {
      if (!name) return false
      const text = isRoute(e) ? name : name + ':' + e.port
      const at = message.indexOf(text)
      return at >= 0 && !/[\d.]/.test(message[at + text.length] ?? '')
    })
}
