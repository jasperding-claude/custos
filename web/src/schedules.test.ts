// @vitest-environment jsdom
import { expect, it, vi } from 'vitest'
import type { Schedule, Transport } from './api'
import { open, click, button, main, field, change, settle, base } from './testBackups'
const values = {
  name: '每日',
  connection_id: 1,
  input: {},
  cron: '0 2 * * *',
  zone: 'UTC',
  enabled: true,
  catch_up: false,
  keep_count: 7,
  keep_days: 7,
}
const plan: Schedule = {
  ...values,
  id: 9,
  version: 4,
  plugin: 'generic',
  action: 'dump',
  description: '凌晨',
  next_at: null,
  problem: null,
  failures: 0,
  connection_name: '新名称',
  last_run: null,
  updated_at: 1,
}
const previewSchedule = async () => ({ description: '测试规则', zone: 'UTC', next: [1234000] })
const schedules = async () => ({ items: [plan] })
it('停用保留其他配置，失败时可重试，立即执行切到任务输出', async () => {
  const updateSchedule = vi
    .fn()
    .mockRejectedValueOnce(new Error('计划已过期'))
    .mockResolvedValue(plan)
  const runSchedule = vi.fn().mockResolvedValue({ id: 85 })
  const list = vi.fn(schedules)
  await open({ schedules: list, updateSchedule, runSchedule })
  await click('停用')
  expect(main().textContent).toContain('计划已过期')
  await click('停用')
  expect(updateSchedule).toHaveBeenLastCalledWith(9, 4, { ...values, enabled: false })
  expect(list).toHaveBeenCalledTimes(2)
  await click('立即执行')
  expect(runSchedule).toHaveBeenCalledWith(9)
  expect(document.querySelector('#output')?.textContent).toContain('#85')
})
const run = {
  id: 4,
  kind: 'manual',
  outcome: 'started',
  scheduled_at: 1,
  created_at: 1,
  until_at: null,
  state: 'succeeded',
  task_id: 22,
  detail: null,
}
it('历史按游标追加，关闭后重新打开从头读取，删除必须再次确认', async () => {
  const runs = vi.fn<Transport['runs']>().mockImplementation(async (_, before) =>
    before
      ? {
          items: [
            { ...run, id: 2, kind: 'scheduled', state: null, task_id: null, outcome: 'missed' },
          ],
          next: null,
        }
      : { items: [run], next: 4 },
  )
  const deleteSchedule = vi.fn()
  await open({ schedules, runs, deleteSchedule })
  await click('历史')
  await click('加载更多')
  expect(runs).toHaveBeenLastCalledWith(9, 4)
  const dialog = field('[aria-label="执行历史"]')
  expect(dialog.textContent).toContain('错过')
  expect(dialog.textContent).toContain('任务 #22')
  dialog.querySelector<HTMLButtonElement>('.buttons button')!.click()
  await settle()
  expect(dialog.hasAttribute('open')).toBe(false)
  await click('历史')
  expect(dialog.textContent).not.toContain('错过')
  await click('删除计划')
  expect(deleteSchedule).not.toHaveBeenCalled()
  await click('确认删除计划')
  expect(deleteSchedule).toHaveBeenCalledWith(9, 4)
  expect(dialog.hasAttribute('open')).toBe(false)
})
it('历史中进入关联任务关闭对话框', async () => {
  const router = await open({ schedules, runs: async () => ({ items: [run], next: null }) })
  await click('历史')
  field('[aria-label="执行历史"] a').click()
  await settle()
  expect(router.currentRoute.value.path).toBe('/tasks/22')
})
function control(label: string) {
  return [...main().querySelectorAll('.editor label')]
    .find(
      (x) =>
        x.firstChild?.textContent?.trim() === label || x.lastChild?.textContent?.startsWith(label),
    )!
    .querySelector<HTMLInputElement>('input,select')!
}
it('预览报错禁止保存，更换规则生成对应表达式并保存启用和补跑选项', async () => {
  const updateSchedule = vi.fn().mockResolvedValue(plan)
  const preview = vi.fn(previewSchedule).mockRejectedValueOnce(new Error('无效时区'))
  await open({ schedules, previewSchedule: preview, updateSchedule })
  await click('修改')
  expect(main().textContent).toContain('无效时区')
  expect(button('保存计划').disabled).toBe(true)
  await change(control('时区'), 'Asia/Shanghai')
  await change(control('时间规则'), '每周')
  await change(control('星期'), '3')
  await change(control('时'), '8')
  await change(control('分'), '12')
  expect(preview).toHaveBeenLastCalledWith('12 8 * * 3', 'Asia/Shanghai')
  await change(control('时间规则'), '每月')
  await change(control('日期'), 'L')
  expect(preview).toHaveBeenLastCalledWith('12 8 L * *', 'Asia/Shanghai')
  await change(control('时间规则'), '每 N 小时')
  await change(control('从零点起每'), '4')
  control('启用').click()
  control('错过').click()
  await click('保存计划')
  expect(updateSchedule).toHaveBeenCalledWith(9, 4, {
    ...values,
    enabled: false,
    catch_up: true,
    zone: 'Asia/Shanghai',
    cron: '12 */4 * * *',
  })
  expect(main().querySelector('.editor')).toBeNull()
})
it('新增计划检查参数和失效连接，取消不写入', async () => {
  const createSchedule = vi.fn()
  const plugins: Transport['plugins'] = async () => ({
    errors: [],
    plugins: [
      {
        id: 'generic',
        name: '通用',
        version: '1',
        actions: [
          { ...base, id: 'typed', title: '选择备份', risk: 'safe' },
          { ...base, id: 'raw', title: '文本', risk: 'safe', input_schema: { type: 'object' } },
        ],
      },
    ],
  })
  await open({ plugins, previewSchedule, createSchedule }, '/backups')
  await click('＋ 新增计划…')
  await change(control('计划名称'), '校验')
  await change(control('连接'), '1')
  await click('保存计划')
  expect(main().textContent).toContain('请检查标记的字段')
  await change(control('动作'), '/action/generic/raw')
  await change(field('.editor textarea'), '{')
  await click('保存计划')
  expect(main().textContent).toContain('请输入有效的 JSON')
  await change(field('.editor textarea'), '{}')
  await change(control('连接'), '')
  field('.editor form').dispatchEvent(new Event('submit', { cancelable: true }))
  await settle()
  expect(main().textContent).toContain('请重新选择有效连接')
  await click('取消')
  expect(main().querySelector('.editor')).toBeNull()
  expect(createSchedule).not.toHaveBeenCalled()
})
it('状态栏显示最早计划，未知时区在列表中显示标准时间', async () => {
  const next = Date.now() + 3600000
  await open({
    schedules: async () => ({
      items: [
        { ...plan, name: '晚', next_at: next + 1000 },
        { ...plan, id: 10, name: '早', next_at: next },
        { ...plan, id: 11, zone: 'Unknown', enabled: false, next_at: 1 },
      ],
    }),
  })
  expect(document.querySelector('footer')?.textContent).toContain('UTC · 早')
  expect(main().textContent).toContain('01-01T00:00')
})
it('根级网络图计划保存时提交新增的目标和连线', async () => {
  const createSchedule = vi.fn().mockResolvedValue(plan)
  const plugins: Transport['plugins'] = async () => ({
    errors: [],
    plugins: [
      {
        id: 'generic',
        name: '通用',
        version: '1',
        actions: [
          {
            ...base,
            id: 'probe',
            title: '检测',
            risk: 'safe',
            input_schema: { type: 'object', format: 'custos-topology' },
          },
        ],
      },
    ],
  })
  await open({ plugins, createSchedule, previewSchedule })
  await click('＋ 新增计划…')
  await change(control('计划名称'), '巡检')
  const address = field('.editor [aria-label="新节点地址"]')
  expect(address).toBeTruthy()
  await change(address, 'edge.test')
  await click('添加目标')
  await click('保存计划')
  expect(createSchedule).toHaveBeenCalledWith(
    'generic',
    'probe',
    expect.objectContaining({
      name: '巡检',
      input: expect.objectContaining({
        nodes: expect.arrayContaining([expect.objectContaining({ address: 'edge.test' })]),
        edges: [expect.objectContaining({ protocol: 'route' })],
      }),
    }),
  )
})
