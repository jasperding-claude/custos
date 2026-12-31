// @vitest-environment jsdom
import { describe, expect, it, vi } from 'vitest'
import { segments } from './metrics'
import { createApp } from 'vue'
import MetricCharts from './MetricCharts.vue'
import type { History, Series, Transport } from './api'

describe('指标曲线', () => {
  const base = { id: 'a', title: '指标', unit: '个', max: null }
  it('不跨越缺失值和汇总断点，单点可见，横轴使用真实时间', () => {
    const points: Series['points'] = [
      [0, 0, true],
      [30000, 1, false],
      [60000, null, true],
      [90000, 2, false],
      [3300000, 3, true],
      [3600000, 4, false],
    ]
    const plot = segments({ ...base, points }, 3600000, 1, false)
    expect(plot.path.match(/M/g)).toHaveLength(3)
    expect(plot.path.match(/L/g)).toHaveLength(2)
    expect(plot.dots.map((p) => p.t)).toEqual([90000, 3600000])
    expect(plot.points[4].x).toBeGreaterThan(350)
  })
  it('空数据和恒定数据没有无效坐标', () => {
    for (const v of [null, 0, 100]) {
      const plot = segments({ ...base, points: [[0, v, true]] }, 0, 24, true)
      expect(plot.empty).toBe(v === null)
      expect(Number.isFinite(plot.points[0].y)).toBe(true)
    }
  })
})

const metrics = vi.hoisted(() => vi.fn<Transport['metrics']>())
vi.mock('./session', () => ({ useSession: () => ({ api: { metrics } }) }))
vi.mock('./workspace', () => ({ useTab: () => ({ background: false }) }))

it('等待凭据和首次采集时只显示一行，获得数据后恢复正常刷新间隔', async () => {
  vi.useFakeTimers()
  const history: History = {
    now: 10000,
    waiting_unlock: true,
    auth_failed: false,
    failed: false,
    series: [],
  }
  metrics.mockImplementation(async () => ({ ...history }))
  const el = document.createElement('div')
  const app = createApp(MetricCharts, {
    connection: {
      id: 1,
      name: 'db',
      plugin: 'db',
      version: 1,
      environment: 'test',
      config: {},
      secrets: ['password'],
      last_test: null,
    },
    paused: false,
    live: [],
  })
  try {
    app.mount(el)
    await vi.advanceTimersByTimeAsync(0)
    expect(el.textContent).toContain('等待解锁凭据')
    expect(el.children).toHaveLength(1)
    history.waiting_unlock = false
    await vi.advanceTimersByTimeAsync(5000)
    expect(el.textContent).toContain('等待首次采集')
    expect(el.children).toHaveLength(1)
    history.series = [
      { id: 'a', title: '连接数', unit: '个', max: null, points: [[10000, 3, true]] },
    ]
    await vi.advanceTimersByTimeAsync(5000)
    expect(el.querySelector('.plots svg')).toBeTruthy()
    metrics.mockClear()
    await vi.advanceTimersByTimeAsync(29999)
    expect(metrics).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(1)
    expect(metrics).toHaveBeenCalledTimes(2)
  } finally {
    app.unmount()
    vi.useRealTimers()
  }
})
it('可见时重试失败的采集，切换指标、区间并用鼠标和键盘读数', async () => {
  vi.useFakeTimers()
  metrics.mockReset().mockRejectedValue(new Error())
  const el = document.createElement('div')
  const app = createApp(MetricCharts, {
    connection: {
      id: 1,
      name: 'db',
      plugin: 'db',
      version: 1,
      environment: 'test',
      config: {},
      secrets: [],
      last_test: null,
    },
    paused: false,
    live: [],
  })
  try {
    app.mount(el)
    await vi.advanceTimersByTimeAsync(0)
    expect(el.textContent).toContain('指标不可用，请刷新重试')
    const hidden = vi.spyOn(document, 'hidden', 'get').mockReturnValue(true)
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(0)
    metrics.mockResolvedValue({
      now: 3600000,
      waiting_unlock: false,
      auth_failed: false,
      failed: false,
      series: ['读', '写'].map((id) => ({
        id,
        title: id,
        unit: '次',
        max: null,
        points: [
          [0, 1, true],
          [3600000, 7, false],
        ],
      })),
    })
    hidden.mockReturnValue(false)
    document.dispatchEvent(new Event('visibilitychange'))
    await vi.advanceTimersByTimeAsync(0)
    el.querySelectorAll('button')[1].click()
    el.querySelector<HTMLButtonElement>('.ranges button:last-child')!.click()
    await vi.advanceTimersByTimeAsync(0)
    expect(metrics).toHaveBeenCalledWith(1, 168, expect.anything())
    expect(el.querySelector('.plots b')?.textContent).toContain('写')
    const svg = el.querySelector('.mini svg')!
    vi.spyOn(svg, 'getBoundingClientRect').mockReturnValue(new DOMRect(20, 70, 200, 30))
    const send = async (e: Event) => {
      svg.dispatchEvent(e)
      await vi.advanceTimersByTimeAsync(0)
      return svg.getAttribute('aria-valuetext')
    }
    expect(await send(new FocusEvent('focus'))).toContain('7 次')
    expect(await send(new KeyboardEvent('keydown', { key: 'ArrowLeft' }))).toContain('1 次')
    expect(await send(new KeyboardEvent('keydown', { key: 'End' }))).toContain('7 次')
    expect(await send(new FocusEvent('blur'))).toBe('')
    expect(await send(new MouseEvent('pointermove', { clientX: 40 }))).toContain('1 次')
    expect(el.querySelector<HTMLElement>('.reading')?.style.top).toBe('34px')
    expect(await send(new MouseEvent('pointerleave'))).toBe('')
  } finally {
    app.unmount()
    vi.restoreAllMocks()
    vi.useRealTimers()
  }
})
