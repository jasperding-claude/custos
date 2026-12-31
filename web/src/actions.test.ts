// @vitest-environment jsdom
import { it, expect, vi } from 'vitest'
import {
  api,
  catalog,
  open,
  root,
  router,
  saved,
  field,
  click,
  button,
  settle,
  type,
  done,
} from './testWorkspace'
import type { Schema } from './api'
function configure(input_schema: Schema) {
  const p = catalog.plugins[0]
  vi.mocked(api.plugins).mockResolvedValue({
    errors: [],
    plugins: [
      { ...p, actions: p.actions.map((a) => (a.id === 'view' ? { ...a, input_schema } : a)) },
    ],
  })
}
it('未知输入按 JSON 提交，校验失败保留内容，修改参数后可以重用', async () => {
  configure({ type: 'object' })
  await open('/action/db/view')
  await type('JSON 参数', '{')
  await click('执行动作')
  expect(root.textContent).toContain('请输入有效的 JSON')
  expect(api.create).not.toHaveBeenCalled()
  await type('JSON 参数', '{"x":1}')
  await click('执行动作')
  expect(api.create).toHaveBeenCalledWith('db', 'view', { x: 1 }, 1, undefined)
  await click('修改参数')
  expect(JSON.parse(field('JSON 参数').value)).toEqual({ x: 1 })
})
it('恢复的结果不属于该动作时丢弃，避免展示错误结果', async () => {
  const path = '/action/db/view'
  done('db', 'check', {})
  localStorage.setItem('custos.tabs', JSON.stringify([{ path, output: 1 }]))
  await open(path)
  expect(button('执行动作')).toBeTruthy()
  expect(root.textContent).not.toContain('check 的结果')
})
it('再次执行覆盖已打开的草稿，已删除连接必须明确选择，字符串数组逐行编辑并校验下限', async () => {
  configure({
    type: 'object',
    properties: { names: { type: 'array', items: { type: 'string' }, minItems: 2 } },
    required: ['names'],
  })
  done('db', 'view', { names: ['原值'] }, { connection_id: null })
  await open('/action/db/view')
  await router.push('/tasks/1')
  await settle()
  root.querySelector<HTMLAnchorElement>('main a[href="/action/db/view"]')!.click()
  await settle()
  expect(field('第 1 行').value).toBe('原值')
  expect(root.textContent).toContain('原来的连接已删除，请明确选择目标连接')
  await type('连接', '1')
  await click('执行动作')
  expect(root.textContent).toContain('行数超出限制')
  expect(api.create).not.toHaveBeenCalled()
  await click('＋ 添加一行')
  await type('第 2 行', '追加')
  await click('执行动作')
  expect(api.create).toHaveBeenCalledWith('db', 'view', { names: ['原值', '追加'] }, 1, undefined)
})
it('预览提交与读取失败都允许重试，剪贴板不可用时提示手动复制', async () => {
  await open('/action/db/kill')
  await type('编号', '7')
  vi.mocked(api.create).mockRejectedValueOnce(new Error('拒绝预览'))
  await click('预览影响')
  expect(root.textContent).toContain('拒绝预览')
  vi.mocked(api.task).mockRejectedValueOnce(new Error('读预览失败'))
  await click('预览影响')
  expect(root.textContent).toContain('读预览失败')
  expect(field('确认名称')).toBeNull()
  vi.mocked(api.create).mockImplementationOnce(async (p, a, i) =>
    done(p, a, i, { result: { command: 'stop 7' } }),
  )
  await click('预览影响')
  await click('⧉ 复制')
  expect(root.textContent).toContain('无法访问剪贴板，请手动复制')
  expect(button('终止')?.disabled).toBe(true)
})
it('恢复预览时连接读取失败，关闭确认并说明原因', async () => {
  await open('/action/db/kill')
  await type('编号', '8')
  await click('预览影响')
  expect(field('确认名称')).toBeTruthy()
  await router.push('/tasks')
  await settle()
  vi.mocked(api.connections).mockRejectedValue(new Error('连接清单不可用'))
  await router.push('/action/db/kill')
  await settle()
  expect(root.querySelector('main')?.textContent).toContain('连接清单不可用')
  expect(field('确认名称')).toBeNull()
})
it('改密冻结时提供处理入口，阻止提交动作', async () => {
  saved[0] = { ...saved[0], rotation_task: 6 }
  await open('/action/db/view')
  expect(root.querySelector('main .warn a')?.getAttribute('href')).toBe('/connections/1')
  expect(button('执行动作')?.disabled).toBe(true)
  root.querySelector<HTMLFormElement>('main form')!.requestSubmit()
  await settle()
  expect(api.create).not.toHaveBeenCalled()
})
it('没有可写密码字段时拒绝改密提交并提示核对', async () => {
  const p = catalog.plugins[0]
  vi.mocked(api.plugins).mockResolvedValue({
    errors: [],
    plugins: [
      {
        ...p,
        connection: { schema: { type: 'object', properties: {} }, test: 'check' },
        actions: p.actions.map((a) =>
          a.id === 'kill' ? { ...a, implements: 'credential.rotate/v1' } : a,
        ),
      },
    ],
  })
  api.rotate = vi.fn()
  await open('/action/db/kill')
  await type('编号', '1')
  await click('预览影响')
  await click('随机生成 24 位')
  await type('确认名称', '生产库')
  await click('终止')
  expect(root.textContent).toContain('请核对连接和新密码')
  expect(api.rotate).not.toHaveBeenCalled()
})
it('枚举与布尔选择保留原始类型并提交给动作', async () => {
  configure({
    type: 'object',
    properties: { mode: { type: 'string', enum: ['full', 'quick'] }, enabled: { type: 'boolean' } },
    required: ['mode', 'enabled'],
  })
  await open('/action/db/view')
  await type('mode', 'quick')
  await type('enabled', 'false')
  await click('执行动作')
  expect(api.create).toHaveBeenCalledWith(
    'db',
    'view',
    { mode: 'quick', enabled: false },
    1,
    undefined,
  )
})
it('根级网络图新增目标后动作直接提交节点和连线', async () => {
  configure({ type: 'object', format: 'custos-topology' })
  await open('/action/db/view')
  expect(field('新节点地址')).toBeTruthy()
  await type('新节点地址', 'db.test')
  await type('新节点端口', '443')
  await click('添加目标')
  await click('执行动作')
  expect(api.create).toHaveBeenCalledWith(
    'db',
    'view',
    {
      nodes: [
        expect.objectContaining({ kind: 'local' }),
        expect.objectContaining({ address: 'db.test' }),
      ],
      edges: [expect.objectContaining({ source: 'local', protocol: 'tcp', port: 443 })],
    },
    1,
    undefined,
  )
})
