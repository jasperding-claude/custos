// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest'
import { createApp, h, nextTick, ref, type App } from 'vue'
import { createPinia } from 'pinia'
import { createMemoryHistory, createRouter } from 'vue-router'
import type { Catalog, Entry } from './api'
import { http } from './http'
import Result from './Result.vue'
import { transport, useSession } from './session'
import { problems, type Graph } from './topology'
import TopologyView from './TopologyView.vue'

Element.prototype.setPointerCapture = () => {}
let app: App, root: HTMLElement
const tick = async () => {
  for (let i = 0; i < 4; i++) await nextTick()
}
function show(render: () => unknown, setup?: (app: App) => void) {
  root = document.body.appendChild(document.createElement('div'))
  app = createApp({ render: render as never })
  setup?.(app)
  app.mount(root)
}
afterEach(() => {
  app.unmount()
  root.remove()
})
const button = (text: string) =>
  Array.from(root.querySelectorAll('button')).find((b) => b.textContent?.includes(text))!
const click = async (text: string) => {
  button(text).click()
  await tick()
}
const field = (label: string) => root.querySelector<HTMLInputElement>(`[aria-label="${label}"]`)!
async function type(e: HTMLInputElement, value: string, event = 'input') {
  e.value = value
  e.dispatchEvent(new Event(event))
  await tick()
}
async function pointer(selector: string, move = [0, 0], shiftKey = false) {
  const svg = root.querySelector('svg')!
  const fire = (type: string, target: Element, x: number, y: number) =>
    target.dispatchEvent(new MouseEvent(type, { bubbles: true, clientX: x, clientY: y, shiftKey }))
  fire('pointerdown', root.querySelector(selector)!, 10, 10)
  if (move[0] || move[1]) fire('pointermove', svg, 10 + move[0], 10 + move[1])
  fire('pointerup', svg, 10 + move[0], 10 + move[1])
  await tick()
}
const classes = (id: string) => root.querySelector(`[data-node="${id}"]`)!.classList

const graph: Graph = {
  nodes: [
    { id: 'local', label: '本机', kind: 'local' },
    { id: 'gw', address: '10.0.0.1', kind: 'gateway' },
    { id: 'db', address: '10.2.0.5', kind: 'host', ports: [{ port: 5432, service: 'PostgreSQL' }] },
    { id: 'web', address: '10.0.0.7', kind: 'host' },
  ],
  edges: [
    {
      id: 'p',
      source: 'local',
      target: 'db',
      protocol: 'tcp',
      port: 5432,
      status: 'unstable',
      message: '丢失 25%',
      metrics: { avg_ms: 3, loss_percent: 25 },
    },
    { id: 'a', source: 'local', target: 'gw', protocol: 'route', status: 'ok' },
    { id: 'b', source: 'gw', target: 'db', protocol: 'route', status: 'ok' },
    { id: 'c', source: 'local', target: 'web', protocol: 'route', status: 'unverified' },
  ],
}
const logs = ['10.2.0.5:5432 第 1 次：连通', '10.2.0.5:54321 关闭', '10.0.0.7 无响应'].map(
  (message, id) => ({ id, task_id: 1, kind: 'log', created_at: 0, payload: { message } }) as Entry,
)

it('查找、链路高亮、连线详情与日志', async () => {
  show(() => h(TopologyView, { graph, logs }))
  await type(field('查找节点'), '5432')
  expect(root.textContent).toContain('找到 1 个')
  expect(classes('web').contains('dim')).toBe(true)
  await type(field('查找节点'), '')
  await pointer('[data-node="db"]')
  expect(root.textContent).toContain('链路：本机 → 10.0.0.1 → 10.2.0.5')
  expect([classes('gw').contains('dim'), classes('web').contains('dim')]).toEqual([false, true])
  expect(root.querySelectorAll('.line.strong')).toHaveLength(2)
  expect(root.textContent).toContain('平均 3 毫秒，丢失 25% 丢失 25%')
  await click('10.2.0.5:5432')
  expect(root.querySelector('pre')!.textContent).toBe('10.2.0.5:5432 第 1 次：连通')
  expect(root.querySelector('.edges [data-status="unstable"]')!.textContent).toMatch(/△\s+不稳定/)
  await pointer('svg')
  expect(root.querySelector('.detail')).toBeNull()
  await click('显示列表')
  expect(root.querySelector('svg')).toBeNull()
  expect(root.querySelectorAll('.nodes li')).toHaveLength(4)
})

it('从结果选取节点，创建网络图并转到接收动作', async () => {
  const schema = {
    type: 'object',
    properties: {
      g: { type: 'object', format: 'custos-topology' },
      count: { type: 'integer', default: 4 },
      extra: { type: 'integer' },
    },
  }
  const action = {
    id: 'check',
    title: '',
    risk: 'safe',
    mobile: true,
    result_view: 'topology',
    input_schema: schema,
  }
  const catalog = {
    plugins: [{ id: 'any', name: '', version: '1', actions: [action] }],
    errors: [],
  }
  const pinia = createPinia()
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/:p(.*)*', component: {} }],
  })
  show(
    () => h(Result, { view: 'topology', data: { ...graph, summary: { notes: ['未测带宽'] } } }),
    (a) => a.use(pinia).use(router).provide(transport, http),
  )
  expect(root.textContent).toContain('未测带宽')
  const session = useSession(pinia)
  session.catalog = catalog as unknown as Catalog
  await tick()
  await pointer('[data-node="web"]', [0, 0], true)
  await type(field('查找节点'), 'postgres')
  await click('选取找到的 1 个')
  await click('用所选 2 个节点')
  await vi.waitFor(() => expect(router.currentRoute.value.path).toBe('/action/any/check'))
  const input = session.repeat!.input as { g: Graph; count: number }
  expect(session.repeat).toMatchObject({ plugin: 'any', action: 'check' })
  expect(Object.keys(input).sort()).toEqual(['count', 'g'])
  expect(input.g.nodes.map((n) => n.id)).toEqual(['local', 'db', 'web'])
  expect(input.g.edges.map((e) => [e.target, e.port])).toEqual([
    ['db', 5432],
    ['web', undefined],
  ])
  expect(problems(input.g)).toEqual({})
})

it('编辑：添加目标、连线、改端口、拖动与删除', async () => {
  const model = ref<Graph>({ nodes: [{ id: 'local', label: '本机', kind: 'local' }], edges: [] })
  const submit = vi.fn((e: Event) => e.preventDefault())
  show(() =>
    h('form', { onSubmit: submit }, [
      h(TopologyView, {
        editable: true,
        graph: model.value,
        'onUpdate:graph': (g: Graph) => (model.value = g),
      }),
    ]),
  )
  await tick()
  expect(root.textContent).toContain('请至少添加一条连线')
  await click('添加目标')
  expect(root.querySelector('[role=alert]')!.textContent).toBe('请填写地址')
  const add = async (label: string, address: string, ports: string) => {
    await type(field('新节点名称'), label)
    await type(field('新节点地址'), address)
    await type(field('新节点端口'), ports)
    await click('添加目标')
  }
  await add('数据库', '10.0.0.5', '5432，22')
  await add('应用', 'app.test', '')
  expect(model.value.edges.map((e) => [e.source, e.target, e.port, e.protocol])).toEqual([
    ['local', 'n2', 5432, 'tcp'],
    ['local', 'n2', 22, 'tcp'],
    ['local', 'n3', undefined, 'route'],
  ])
  expect(problems(model.value)).toEqual({})

  for (let i = 0; i < 2; i++) {
    await type(field('连接到'), 'n2', 'change')
    await type(field('连线端口'), '5432')
    await click('添加连线')
  }
  expect(model.value.edges).toHaveLength(4)
  const ports = root.querySelectorAll<HTMLInputElement>('.edges input')
  await type(ports[0], '70000', 'change')
  expect(root.textContent).toContain('端口须为 1 至 65535')
  await type(root.querySelectorAll<HTMLInputElement>('.edges input')[0], '443', 'change')
  expect(problems(model.value)).toEqual({})
  expect(model.value.edges.find((e) => e.id === 'e3')).toMatchObject({ protocol: 'tcp', port: 443 })

  await pointer('[data-node="n2"]', [30, 40])
  expect(model.value.nodes.every((n) => Number.isInteger(n.x))).toBe(true)
  await click('自动排列')
  expect(model.value.nodes.every((n) => n.x === undefined)).toBe(true)
  await pointer('[data-node="n2"]')
  await click('删除节点')
  expect(model.value.nodes.map((n) => n.id)).toEqual(['local', 'n3'])
  expect(model.value.edges.map((e) => e.id)).toEqual(['e3'])
  expect(submit).not.toHaveBeenCalled()
})

it('网络图结果表用方向键切换连线并同步详情', async () => {
  show(() => h(TopologyView, { graph, logs }))
  const buttons = root.querySelectorAll<HTMLButtonElement>('.edge-table button')
  buttons[0].focus()
  buttons[0].dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }))
  await tick()
  expect(document.activeElement).toBe(buttons[1])
  expect(buttons[1].closest('tr')?.getAttribute('aria-selected')).toBe('true')
  expect(root.querySelector('.detail h3')?.textContent).toContain('10.0.0.1')
})
it('缩放和拖动画布后可自动排列复位，取消点击不改变选择', async () => {
  show(() => h(TopologyView, { graph }))
  await tick()
  const svg = root.querySelector('svg')!
  const transform = () => svg.querySelector('g')!.getAttribute('transform')!
  const scale = () => Number(transform().split('scale(')[1].slice(0, -1))
  const initial = transform(),
    k = scale()
  field('缩小').click()
  expect(scale()).toBeCloseTo(k * 0.8)
  field('放大').click()
  expect(scale()).toBeCloseTo(k)
  svg.dispatchEvent(new WheelEvent('wheel', { ctrlKey: true, deltaY: 100 }))
  expect(scale()).toBeLessThan(k)
  const before = scale()
  for (const [type, scale] of [
    ['gesturestart', 1],
    ['gesturechange', 2],
  ] as const)
    svg.dispatchEvent(Object.assign(new Event(type), { scale, clientX: 50, clientY: 10 }))
  expect(scale()).toBeCloseTo(before * 2)
  const zoomed = transform()
  await pointer('svg', [35, 40])
  expect(transform()).not.toBe(zoomed)
  await click('自动排列')
  expect(transform()).toBe(initial)
  root
    .querySelector('[data-node="db"]')!
    .dispatchEvent(new MouseEvent('pointerdown', { bubbles: true }))
  svg.dispatchEvent(new Event('pointercancel'))
  svg.dispatchEvent(new Event('pointerup'))
  await tick()
  expect(root.querySelector('.detail')).toBeNull()
  await pointer('[data-line]')
  expect(root.querySelector('.detail')).toBeTruthy()
  field('关闭详情').click()
  await tick()
  expect(root.querySelector('.detail')).toBeNull()
  const rows = root.querySelectorAll<HTMLTableRowElement>('.edge-table tbody tr')
  rows[0].click()
  await tick()
  expect(rows[0].getAttribute('aria-selected')).toBe('true')
  rows[1].dispatchEvent(new MouseEvent('contextmenu'))
  await tick()
  expect(rows[1].getAttribute('aria-selected')).toBe('true')
})
it('列表按状态筛选，详情与复选框同步选取，替换图后清空选择', async () => {
  const model = ref<Graph>(graph)
  show(() => h(TopologyView, { graph: model.value, pickable: true }))
  await click('显示列表')
  await type(field('按状态筛选'), 'unstable', 'change')
  expect(root.querySelector('.nodes')!.textContent).toContain('10.2.0.5')
  expect(root.querySelector('.nodes')!.textContent).not.toContain('10.0.0.7')
  field('选取 10.2.0.5').click()
  await click('10.2.0.5')
  expect(button('取消选取')).toBeTruthy()
  await click('取消选取')
  expect(field('选取 10.2.0.5').checked).toBe(false)
  field('选取 10.2.0.5').click()
  await tick()
  await click('清空选取')
  expect(field('选取 10.2.0.5').checked).toBe(false)
  field('选取 10.2.0.5').click()
  await type(field('按状态筛选'), '', 'change')
  model.value = {
    ...graph,
    nodes: [{ ...graph.nodes[0], ports: [{ port: 80, service: 'HTTP' }] }, ...graph.nodes.slice(1)],
  }
  await tick()
  expect(field('选取 10.2.0.5').checked).toBe(false)
  await click('本机')
  expect(root.textContent).toContain('开放端口：80 HTTP')
})
it('编辑节点属性与带宽要求，清除配置再删除连线', async () => {
  const model = ref<Graph>({ ...graph, edges: [graph.edges[0]] })
  show(() =>
    h(TopologyView, {
      graph: model.value,
      editable: true,
      'onUpdate:graph': (g: Graph) => (model.value = g),
    }),
  )
  const enter = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })
  field('新节点名称').dispatchEvent(enter)
  expect(enter.defaultPrevented).toBe(true)
  await pointer('[data-line]')
  const inputs = root.querySelectorAll<HTMLInputElement>('.detail label input,.detail label select')
  await type(inputs[0], ' 目标 ', 'change')
  await type(inputs[1], 'db.test', 'change')
  await type(inputs[2], 'gateway', 'change')
  expect(model.value.nodes[2]).toMatchObject({ label: '目标', address: 'db.test', kind: 'gateway' })
  const bandwidth = fieldByPlaceholder('Mbit/s，留空不测')
  const port = fieldByPlaceholder('默认 5201')
  await type(bandwidth, '50', 'change')
  await type(port, '5800', 'change')
  expect(model.value.edges[0].bandwidth).toEqual({ min_mbps: 50, port: 5800 })
  await type(bandwidth, '', 'change')
  await type(port, '', 'change')
  expect(model.value.edges[0]).not.toHaveProperty('bandwidth')
  await click('删除连线')
  expect(model.value.edges).toHaveLength(0)
})
function fieldByPlaceholder(text: string) {
  return root.querySelector<HTMLInputElement>('[placeholder="' + text + '"]')!
}
