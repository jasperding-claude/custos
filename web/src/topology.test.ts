import { expect, it } from 'vitest'
import {
  extract,
  freshId,
  isGraph,
  layout,
  lines,
  mentions,
  parents,
  pathTo,
  portList,
  problems,
  search,
  worst,
  type Graph,
} from './topology'

const found: Graph = {
  nodes: [
    { id: 'local', label: '本机', address: '10.1.0.2', kind: 'local' },
    { id: '10.1.0.1', address: '10.1.0.1', kind: 'gateway', ports: [] },
    {
      id: '10.2.0.10',
      address: '10.2.0.10',
      kind: 'host',
      ports: [
        { port: 22, service: 'SSH' },
        { port: 5432, service: 'PostgreSQL' },
      ],
    },
    { id: '10.2.0.9', address: '10.2.0.9', kind: 'host', ports: [] },
  ],
  edges: [
    {
      id: 'p1',
      source: 'local',
      target: '10.2.0.10',
      protocol: 'tcp',
      port: 22,
      service: 'SSH',
      status: 'ok',
      metrics: { avg_ms: 1 },
    },
    {
      id: 'p2',
      source: 'local',
      target: '10.2.0.10',
      protocol: 'tcp',
      port: 5432,
      service: 'PostgreSQL',
      status: 'unstable',
    },
    { id: 'r1', source: 'local', target: '10.1.0.1', protocol: 'route', status: 'ok' },
    { id: 'r2', source: '10.1.0.1', target: '10.2.0.10', protocol: 'route', status: 'ok' },
    { id: 'r3', source: '10.1.0.1', target: '10.2.0.9', protocol: 'route', status: 'unverified' },
  ],
}

it('链路优先沿网络路径，而不是端口直连', () => {
  const from = parents(found)
  expect(pathTo(from, '10.2.0.10')).toEqual(['local', '10.1.0.1', '10.2.0.10'])
  const drawn: Graph = {
    nodes: [{ id: 'a' }, { id: 'me', kind: 'local' }, { id: 'lost' }],
    edges: [{ id: '1', source: 'me', target: 'a', port: 1 }],
  }
  expect(pathTo(parents(drawn), 'a')).toEqual(['me', 'a'])
  expect(pathTo(parents(drawn), 'lost')).toEqual(['lost'])
})

it('按层布局、按数值排序，保留已有坐标', () => {
  const at = layout(found)
  const x = (id: string) => at.get(id)!.x
  expect(x('local')).toBeLessThan(x('10.1.0.1'))
  expect(x('10.1.0.1')).toBeLessThan(x('10.2.0.9'))
  expect(at.get('10.2.0.9')!.y).toBeLessThan(at.get('10.2.0.10')!.y)
  const moved = { ...found, nodes: found.nodes.map((n) => ({ ...n, x: 5, y: 6 })) }
  expect(layout(moved).get('local')).toEqual({ x: 5, y: 6 })
  expect(layout(moved, false).get('10.1.0.1')).toEqual(at.get('10.1.0.1'))
})

it('新节点避开已摆放的节点', () => {
  const at = layout(found)
  const graph = {
    ...found,
    nodes: [...found.nodes.map((n) => ({ ...n, ...at.get(n.id)! })), { id: 'new' }],
    edges: [...found.edges, { id: 'n', source: '10.1.0.1', target: 'new' }],
  }
  const spots = [...layout(graph).entries()]
  const mine = spots.find(([id]) => id === 'new')![1]
  for (const [id, p] of spots)
    if (id !== 'new')
      expect(Math.abs(p.x - mine.x) >= 190 || Math.abs(p.y - mine.y) >= 64).toBe(true)
  expect(portList('22, 5432，22')).toEqual([22, 5432])
  expect(portList('')).toEqual([])
  expect(portList('0')).toBeUndefined()
  expect(portList('a')).toBeUndefined()
})

it('一千个节点互不重叠且能快速完成', () => {
  const big: Graph = { nodes: [{ id: 'local', kind: 'local' }], edges: [] }
  for (let i = 0; i < 1000; i++) {
    big.nodes.push({ id: 'n' + i })
    big.edges.push({ id: 'e' + i, source: 'local', target: 'n' + i, port: 1 })
  }
  const start = performance.now()
  const at = layout(big)
  expect(lines(big)).toHaveLength(1000)
  expect(performance.now() - start).toBeLessThan(1000)
  expect(new Set([...at.values()].map((p) => p.x + ',' + p.y)).size).toBe(1001)
})

it('归并连线，有链路的节点不再画端口直线', () => {
  expect(lines(found).map((l) => [l.source, l.target, l.status])).toEqual([
    ['local', '10.1.0.1', 'ok'],
    ['10.1.0.1', '10.2.0.10', 'ok'],
    ['10.1.0.1', '10.2.0.9', 'unverified'],
  ])
  const drawn: Graph = {
    nodes: [{ id: 'me', kind: 'local' }, { id: 'db' }],
    edges: [1, 2, 3].map((port) => ({ id: 'e' + port, source: 'me', target: 'db', port })),
  }
  expect(lines(drawn)).toMatchObject([{ label: '3 个端口', status: undefined }])
  expect(worst([{ status: 'ok' }, { status: 'failed' }] as never)).toBe('failed')
})

it('按地址、端口、服务与状态查找', () => {
  const find = (text: string, status = '') => [...(search(found, { text, status }) ?? [])]
  expect(find('10.2.0')).toEqual(['10.2.0.10', '10.2.0.9'])
  expect(find('5432')).toEqual(['10.2.0.10'])
  expect(find('543')).toEqual([])
  expect(find('postgres 22')).toEqual(['10.2.0.10'])
  expect(find('', 'unverified')).toEqual(['10.2.0.9'])
  expect(find('ssh', 'failed')).toEqual([])
  expect(search(found, { text: ' ', status: '' })).toBeUndefined()
})

it('提取为可验证的网络图，不带上次结果', () => {
  const graph = extract(found, new Set(['10.2.0.10', '10.2.0.9']))
  expect(graph.nodes.map((n) => n.id)).toEqual(['local', '10.2.0.10', '10.2.0.9'])
  expect(graph.edges).toEqual([
    { id: 'p1', source: 'local', target: '10.2.0.10', protocol: 'tcp', port: 22 },
    { id: 'p2', source: 'local', target: '10.2.0.10', protocol: 'tcp', port: 5432 },
    { id: 'check:10.2.0.9', source: 'local', target: '10.2.0.9', protocol: 'route' },
  ])
  expect(graph.nodes[0]).toEqual({ id: 'local', label: '本机', kind: 'local' })
  expect(isGraph(graph)).toBe(true)
  expect(problems(graph)).toEqual({})
})

it('识别不完整的结构与编辑错误', () => {
  for (const bad of [
    null,
    {},
    { nodes: [], edges: 1 },
    { nodes: [{ id: 'a' }, { id: 'a' }], edges: [] },
    { nodes: [{ id: 'a' }], edges: [{ id: 'e', source: 'a', target: 'gone' }] },
  ])
    expect(isGraph(bad)).toBe(false)
  expect(problems({ nodes: [{ id: 'a' }], edges: [] })['']).toContain('设为本机')
  const graph: Graph = {
    nodes: [{ id: 'me', kind: 'local' }, { id: 'b' }, { id: 'c' }],
    edges: [
      { id: '1', source: 'me', target: 'b', port: 70000 },
      { id: '2', source: 'b', target: 'c', port: 1 },
    ],
  }
  expect(problems(graph)).toEqual({ 1: '端口须为 1 至 65535', b: '请填写地址' })
  graph.nodes[1].address = 'b.test'
  graph.edges[0] = { ...graph.edges[0], port: 1, bandwidth: { min_mbps: 100 } }
  expect(problems(graph)).toEqual({})
  graph.edges[0].bandwidth = { port: 0 }
  expect(problems(graph)[1]).toContain('带宽')
  expect(freshId([{ id: 'n2' }], 'n')).toBe('n3')
})

it('连线对应的日志不混入相近的地址和端口', () => {
  const is = mentions(found, { id: '', source: 'local', target: '10.2.0.10', port: 80 })
  expect(is('10.2.0.10:80 开放')).toBe(true)
  expect(is('[本机 → 10.2.0.10:80] 连通')).toBe(true)
  expect(is('10.2.0.10:8080 开放')).toBe(false)
  const route = mentions(found, { id: '', source: 'local', target: '10.1.0.1' })
  expect(route('10.1.0.1 ICMP')).toBe(true)
  expect(route('10.1.0.10 ICMP')).toBe(false)
})
