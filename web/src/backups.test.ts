// @vitest-environment jsdom
import { it, expect, vi } from 'vitest'
import { ApiError, type Task, type Schedule, type Summary, type Transport } from './api'
import { day, health } from './backups'
import { file, settle, main, open, button, click, change, field } from './testBackups'
it('按能力预填目标与备份编号，确认预览及自动备份，显示跳转', async () => {
  const preview = {
    id: 20,
    state: 'succeeded',
    ended_at: 2,
    result: { text: '覆盖目标 A', backup_before: { action: 'dump' } },
  } as Task
  const done = {
    ...preview,
    id: 21,
    plugin: 'generic',
    action: 'recover',
    backup_before: 19,
    connection_id: 1,
  }
  const create = vi.fn(async (_: string, a: string) => (a === 'pre' ? preview : done))
  await open({ create, task: async (id) => (id === 20 ? preview : done) })
  await click('回滚…')
  expect(field('[aria-label="副本"]').value).toBe('11')
  expect(field('[aria-label="连接"]').value).toBe('1')
  await click('预览影响')
  const modal = main().querySelector('dialog[open]')!
  expect(modal.textContent).toContain('覆盖目标 A')
  expect(modal.textContent).toContain('先自动备份')
  expect(button('回滚').disabled).toBe(true)
  await change(field('[aria-label="确认名称"]'), '新名称')
  await click('回滚')
  expect(create).toHaveBeenLastCalledWith('generic', 'recover', { artifact: 11 }, 1, {
    name: '新名称',
    preview_task: 20,
  })
  expect(main().querySelector('a[href="/backups?backup=19"]')).toBeTruthy()
})
it('删除必须输入当前名称，锁定不能删，冲突不丢备注', async () => {
  let locked = true
  const remove = vi.fn(async () => {})
  await open({
    backup: async () => ({ ...file, locked }),
    deleteBackup: remove,
    patchBackup: async () => {
      throw new ApiError(409, 'backup_conflict', '冲突')
    },
  })
  await click('更多')
  expect(button('删除').disabled).toBe(true)
  expect(main().textContent).toContain('解除锁定后才能删除')
  await click('关闭')
  locked = false
  await click('更多')
  const input = field('dialog[open] input')
  await change(input, '草稿')
  await click('保存备注')
  expect(main().textContent).toContain('其他人修改')
  expect(input.value).toBe('草稿')
  await click('删除')
  await change(field('[aria-label="确认连接名称"]'), '旧名称')
  expect(button('确认删除').disabled).toBe(true)
  await change(field('[aria-label="确认连接名称"]'), '新名称')
  await click('确认删除')
  expect(remove).toHaveBeenCalledWith(11, '新名称')
})
it('计划规则双向转换并始终使用服务返回的时区和时间', async () => {
  const previewSchedule = vi.fn(async () => ({
    description: '测试规则',
    zone: 'UTC',
    next: [1234000],
  }))
  await open({ previewSchedule })
  await click('＋ 新增计划…')

  const rule = [...main().querySelectorAll('select')].find((s) => s.value === '每天')!

  for (const [text, kind] of [
    ['13 6 * * 3', '每周'],
    ['31 8 19 * *', '每月'],
    ['35 7 L * *', '每月'],
    ['27 */4 * * *', '每 N 小时'],
    ['12 23 * * *', '每天'],
  ]) {
    await change(rule, '自定义')
    await change(field('[placeholder="分 时 日 月 星期"]'), text)
    await change(rule, kind)
    await change(rule, '自定义')
    expect(field('[placeholder="分 时 日 月 星期"]').value).toBe(text)
  }
  await change(field('[placeholder="分 时 日 月 星期"]'), '0 1,2 * * *')
  expect([...rule.options].filter((o) => !o.disabled).map((o) => o.value)).toEqual(['自定义'])
  expect(main().textContent).toContain('测试规则 · UTC')
  expect(main().textContent).toContain('1970-01-01 00:20:34')
})
it('概况区分失败、缺失、校验失败、逾期、仅校验与长期未恢复验证', async () => {
  const plan = {
    name: '每晚',
    enabled: true,
    failures: 3,
    connection_id: 1,
    plugin: 'generic',
    action: 'dump',
    id: 3,
    next_at: 1,
    problem: { message: '重新选择' },
  } as Schedule
  const task = {
    id: 12,
    connection_id: 1,
    plugin: 'generic',
    action: 'dump',
    state: 'failed',
    created_at: 3,
  } as Summary
  await open(
    {
      schedules: async () => ({ items: [plan] }),
      tasks: async () => ({ items: [task], next: null }),
      backups: async () => ({
        items: [
          { ...file, status: 'missing' },
          { ...file, id: 9, status: 'corrupt' },
        ],
        next: null,
      }),
    },
    '/',
  )
  for (const text of [
    '文件缺失',
    '校验失败',
    '最近一次备份失败',
    '连续失败 3 次',
    '需要处理',
    '已逾期',
  ])
    expect(main().textContent).toContain(text)
  expect(health([], [], [], 0).summary).toContain('尚无成功')
  expect(health([file], [], [], 0).summary).toContain('仅校验')
  expect(health([{ ...file, tested_at: 2 }], [], [], 31 * day).summary).toContain('超过 30 天')
})
it('选择器分页，过滤其他插件并禁止选择缺失文件', async () => {
  await open(
    {
      backups: async (before) =>
        before
          ? { items: [file], next: null }
          : {
              items: [
                { ...file, id: 13, plugin: 'other' },
                { ...file, id: 12, status: 'missing' },
              ],
              next: 12,
            },
    },
    '/action/generic/check',
  )
  await click('加载更多备份')
  const select = main().querySelector<HTMLSelectElement>('[aria-label="副本"]')!
  expect([...select.options].map((o) => o.value)).toEqual(['', '12', '11'])
  expect(select.options[1].disabled).toBe(true)
  expect(select.options[2].textContent).toContain('KiB')
})
it.each([
  [[], '从未备份'],
  [[file], '仅校验文件'],
  [[{ ...file, tested_at: 2 }], '超过 30 天'],
  [[{ ...file, tested_at: Date.now() }], '没有自动备份计划'],
] as const)('总览使用当前备份的实际恢复验证时间 %s', async (items, text) => {
  await open({ backups: async () => ({ items: [...items], next: null }) }, '/')
  expect(main().textContent).toContain(text)
})
it('刷新保留选中、筛选、备注，已删除连接不会自动选中另一目标', async () => {
  const orphan = { ...file, current_connection_name: null }
  await open({
    backups: async () => ({ items: [file, { ...orphan, id: 9 }], next: null }),
    backup: async () => orphan,
  })
  await change(field('[aria-label="筛选备份状态"]'), 'available')
  const row = main().querySelector<HTMLElement>('tr[data-row="9"]')!
  row.click()
  row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
  await settle()
  const input = field('dialog[open] input')
  await change(input, '草稿')
  document.querySelector<HTMLButtonElement>('[aria-label="刷新当前视图"]')!.click()
  await settle()
  expect(field('dialog[open] input').value).toBe('草稿')
  expect(row.getAttribute('aria-selected')).toBe('true')
  expect(field('[aria-label="筛选备份状态"]').value).toBe('available')
  await click('关闭')
  row.querySelector('button')!.click()
  await settle()
  expect(field('[aria-label="连接"]').value).toBe('请选择')
  expect(main().textContent).toContain('原来的连接已删除')
})
it('保存计划区分名称重复和版本冲突，并保留当前输入', async () => {
  const previewSchedule = async () => ({ description: '测试规则', zone: 'UTC', next: [1234000] })
  const createSchedule = vi
    .fn()
    .mockRejectedValueOnce(new ApiError(409, 'schedule_exists', ''))
    .mockRejectedValueOnce(new ApiError(409, 'schedule_conflict', ''))
  await open({ previewSchedule, createSchedule })
  await click('＋ 新增计划…')
  const name = field('.editor input[autofocus]')
  await change(name, '规则一')
  await click('保存计划')
  expect(main().textContent).toContain('计划名称重复')
  await click('保存计划')
  expect(main().textContent).toContain('其他人修改')
  expect(name.value).toBe('规则一')
})

it('恢复结论同时考虑备份年龄、实际验证和计划执行情况', async () => {
  await open()
  const now = day * 100
  const recent = { ...file, tested_at: now, created_at: now - 13 * 3600000 }
  const plan = {
    enabled: true,
    next_at: now + day,
    updated_at: 0,
    last_run: { kind: 'scheduled', state: 'succeeded', created_at: 1, scheduled_at: 1 },
  } as Schedule
  expect(health([recent], [], [plan], now).title).toBe('最近备份 13 小时前，可恢复')
  expect(health([{ ...recent, tested_at: null }], [], [plan], now).title).toContain(
    '最近备份 13 小时前，尚未恢复验证',
  )
  const old = { ...recent, created_at: now - 9 * day }
  const stale = health([old], [], [{ ...plan, enabled: false }], now)
  expect(stale.warnings).toEqual(['没有自动备份计划', '已 9 天没有备份'])
  expect(stale.title).not.toContain('可恢复')
  expect(health([old], [], [plan], now).warnings).toEqual([])
  expect(health([old], [], [{ ...plan, last_run: null }], now).warnings).toContain(
    '已 9 天没有备份',
  )
})

it('新备份计划默认保留七份和七天，清空后明确提示不限', async () => {
  await open({ previewSchedule: async () => ({ description: '每天', zone: 'UTC', next: [1234] }) })
  await click('＋ 新增计划…')
  const inputs = [...main().querySelectorAll<HTMLInputElement>('.editor input[type=number]')]
  expect(inputs.map((i) => i.value)).toEqual(['7', '7'])
  for (const input of inputs) await change(input, '')
  expect(main().textContent).toContain('未设置保留上限')
})

it('首页与备份页共享分页，空闲一分钟更新首页，十分钟和手动刷新时重读全部', async () => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] })
  const backups = vi.fn(async (before?: number) =>
    before ? { items: [{ ...file, id: 8 }], next: null } : { items: [file], next: 11 },
  )
  const subscribe = vi.fn<Transport['subscribe']>(() => () => {})
  const router = await open({ backups, subscribe }, '/')
  expect(backups).toHaveBeenCalledTimes(2)
  await router.push('/backups/1')
  await settle()
  await vi.advanceTimersByTimeAsync(59000)
  expect(backups).toHaveBeenCalledTimes(2)
  await vi.advanceTimersByTimeAsync(1000)
  expect(backups).toHaveBeenCalledTimes(3)
  expect(main().querySelector('[data-row="8"]')).toBeTruthy()
  await vi.advanceTimersByTimeAsync(540000)
  expect(backups).toHaveBeenCalledTimes(13)
  subscribe.mock.calls[0][0].event({
    id: 1,
    task_id: 2,
    kind: 'state',
    created_at: 1,
    payload: { state: 'succeeded' },
  })
  await settle()
  expect(backups).toHaveBeenCalledTimes(14)
  document.querySelector<HTMLButtonElement>('[aria-label="刷新当前视图"]')!.click()
  await settle()
  expect(backups).toHaveBeenCalledTimes(16)
})
it('从概况切到连接备份，暂停与继续刷新，加载更多记录', async () => {
  const items = Array.from({ length: 10 }, (_, i) => ({ ...file, id: 20 - i }))
  const router = await open({ backups: async () => ({ items, next: null }) }, '/')
  await click('暂停刷新')
  expect(button('继续刷新')).toBeTruthy()
  await router.push('/backups')
  await settle()
  await change(field('[aria-label="按连接筛选"]'), '1')
  expect(router.currentRoute.value.path).toBe('/backups/1')
  await click('暂停刷新')
  expect(button('继续刷新')).toBeTruthy()
  await click('继续刷新')
  expect(main().querySelectorAll('tbody tr')).toHaveLength(8)
  await click('加载更多备份')
  expect(main().querySelectorAll('tbody tr')).toHaveLength(10)
})
it('深链接打开指定备份后清除查询参数，取消删除清除确认名，锁定后可校验', async () => {
  const patchBackup = vi.fn().mockResolvedValue({ ...file, locked: true })
  const verifyBackup = vi.fn().mockResolvedValue({ id: 66 })
  const router = await open({ patchBackup, verifyBackup }, '/backups?backup=11')
  expect(router.currentRoute.value.fullPath).toBe('/backups')
  expect(main().querySelector('dialog[open]')?.textContent).toContain('备份 #11')
  await click('删除')
  await change(field('[aria-label="确认连接名称"]'), '新名称')
  await click('取消')
  await click('删除')
  expect(field('[aria-label="确认连接名称"]').value).toBe('')
  await click('取消')
  await click('锁定')
  expect(patchBackup).toHaveBeenCalledWith(11, 1, { locked: true })
  expect(button('删除').disabled).toBe(true)
  await click('校验文件')
  expect(verifyBackup).toHaveBeenCalledWith(11)
  expect(router.currentRoute.value.path).toBe('/tasks/66')
})
it('列表及详情都能取消下载，提示可以关闭并重试', async () => {
  const download = vi
    .fn<Transport['download']>()
    .mockImplementation(
      (_, __, signal) =>
        new Promise((_, reject) =>
          signal.addEventListener('abort', () => reject(new Error('下载已取消'))),
        ),
    )
  await open({ download })
  await click('下载')
  expect(main().textContent).toContain('正在下载 #11')
  await click('取消下载')
  expect(main().textContent).toContain('下载已取消')
  field('[aria-label="关闭下载提示"]').click()
  await settle()
  expect(main().textContent).not.toContain('下载已取消')
  await click('更多')
  await click('下载文件')
  await click('取消下载')
  expect(main().querySelector('dialog[open]')?.textContent).toContain('下载已取消')
  field('dialog[open] .buttons button').click()
  await settle()
  download.mockResolvedValueOnce('文件已保存')
  await click('下载')
  expect(download).toHaveBeenLastCalledWith(11, 0, expect.anything())
  expect(main().textContent).toContain('文件已保存')
})
it.each(['其他插件', '读取失败'])('测试恢复时提示备份%s，重新选择可用副本', async (reason) => {
  const backup = vi.fn().mockResolvedValueOnce(file)
  if (reason === '其他插件') backup.mockResolvedValueOnce({ ...file, plugin: 'other' })
  else backup.mockRejectedValueOnce(new Error('读取失败'))
  const backups = vi
    .fn()
    .mockResolvedValueOnce({ items: [file], next: null })
    .mockResolvedValue({ items: [{ ...file, id: 12 }], next: null })
  await open({ backup, backups })
  await click('更多')
  await click('测试恢复')
  expect(main().textContent).toContain(reason)
  await change(field('[aria-label="副本"]'), '12')
  expect(field('[aria-label="副本"]').getAttribute('aria-invalid')).toBe('false')
  expect(main().textContent).not.toContain(reason)
})
it('备份列表读取失败显示原因', async () => {
  await open(
    { backups: vi.fn().mockRejectedValue(new Error('无法列出副本')) },
    '/action/generic/check',
  )
  expect(main().textContent).toContain('无法列出副本')
})
it('展示执行进度，事件重置后清除已结束任务并更新成功和失败数', async () => {
  let observer!: import('./api').Observer
  const now = Date.now()
  const task = {
    ...file,
    id: 22,
    created_at: now,
    state: 'running',
    started_at: now,
    ended_at: null,
    plugin_version: '1',
  }
  let items: Summary[] = [task]
  await open({
    subscribe: (o) => {
      observer = o
      return () => {}
    },
    tasks: async () => ({ items, next: null }),
  })
  const progress = {
    id: 1,
    task_id: 22,
    created_at: now,
    kind: 'progress',
    payload: { message: '打包', percent: 28 },
  }
  observer.event(progress)
  await settle()
  expect(main().textContent).toContain('打包 28%')
  items = ['succeeded', 'failed'].map((state, i) => ({ ...task, id: 22 - i, state, ended_at: now }))
  observer.event({ ...progress, kind: 'state' })
  await settle()
  expect(main().textContent).not.toContain('打包')
  expect(main().textContent).toContain('成功 1，失败 1')
  expect(health([], items, [], now).errors).toContain('没有留存备份')
  expect(health([file], items, [], now).warnings).toContain('最近成功的备份已不在列表中')
  items = []
  observer.reset()
  await settle()
  expect(main().textContent).toContain('成功 0，失败 0')
})
