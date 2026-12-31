// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { createApp, h, nextTick, type App } from 'vue'
import { createPinia } from 'pinia'
import { ApiError, type Preset, type PresetContent } from './api'
import { http } from './http'
import Presets from './Presets.vue'
import { transport } from './session'

let app: App, root: HTMLElement, stored: Preset[]
const loaded = vi.fn(),
  read = vi.fn<() => unknown>()
const api = {
  presets: vi.fn(async () => ({ items: stored.slice() })),
  preset: vi.fn(async (id: number) => stored.find((p) => p.id === id)!),
  createPreset: vi.fn(async (c: PresetContent) => {
    if (stored.some((p) => p.name === c.name))
      throw new ApiError(409, 'preset_exists', '同一动作下已有同名配置')
    const id = stored.length + 1
    const preset = { ...c, id, version: 1, created_at: 0, updated_at: 0 }
    stored.push(preset)
    return preset
  }),
  updatePreset: vi.fn(async (id: number, version: number, name: string, input: unknown) => {
    const preset = stored.find((p) => p.id === id)!
    if (preset.version !== version)
      throw new ApiError(409, 'preset_conflict', '配置已被修改，请刷新后重试')
    return Object.assign(preset, { name, input, version: version + 1 })
  }),
  deletePreset: vi.fn(async (id: number) => {
    stored = stored.filter((p) => p.id !== id)
  }),
}
const flush = async () => {
  for (let i = 0; i < 12; i++) await Promise.resolve()
  await nextTick()
}
const click = async (text: string, nth = 0) => {
  const all = Array.from(root.querySelectorAll('button'))
  all.filter((b) => b.textContent?.trim() === text)[nth].click()
  await flush()
}
const type = async (selector: string, value: string) => {
  const e = root.querySelector<HTMLInputElement>(selector)!
  e.value = value
  e.dispatchEvent(new Event('input'))
  await nextTick()
}
beforeEach(async () => {
  HTMLDialogElement.prototype.showModal = function () {
    this.open = true
  }
  HTMLDialogElement.prototype.close = function () {
    this.open = false
  }
  vi.clearAllMocks()
  const other = { version: 1, created_at: 0, updated_at: 0, input: {} }
  stored = [{ ...other, id: 1, name: '其他动作的配置', plugin: 'p', action: 'other' }]
  read.mockReturnValue({ x: 1 })
  root = document.body.appendChild(document.createElement('div'))
  app = createApp({
    render: () => h(Presets, { plugin: 'p', action: 'a', read, onLoad: loaded }),
  })
  app
    .use(createPinia())
    .provide(transport, { ...http, ...api })
    .mount(root)
  await flush()
})
afterEach(() => {
  app.unmount()
  root.remove()
})

it('保存、更新与另存为', async () => {
  expect(root.textContent).not.toContain('其他动作的配置')
  await type('[aria-label="配置名称"]', '机房')
  await click('保存')
  expect(api.createPreset).toHaveBeenCalledWith(
    {
      name: '机房',
      plugin: 'p',
      action: 'a',
      input: { x: 1 },
    },
    undefined,
  )
  read.mockReturnValue({ x: 2 })
  await click('更新')
  expect(api.updatePreset).toHaveBeenLastCalledWith(2, 1, '机房', { x: 2 }, undefined)
  await type('[aria-label="配置名称"]', '机房 B')
  await click('保存')
  expect(stored.map((p) => p.name)).toEqual(['其他动作的配置', '机房', '机房 B'])
  read.mockReturnValue(undefined)
  await click('更新')
  expect(api.updatePreset).toHaveBeenCalledOnce()
})

it('他人修改后更新会被拒绝，重新载入后可以保存', async () => {
  await type('[aria-label="配置名称"]', '机房')
  await click('保存')
  stored[1] = { ...stored[1], version: 5, input: { x: 9 } }
  await click('更新')
  expect(root.textContent).toContain('配置已被修改')
  await click('载入')
  expect(loaded).toHaveBeenLastCalledWith({ x: 9 }, undefined)
  await click('更新')
  expect(root.textContent).toContain('已保存')
})

it('删除需要确认', async () => {
  await type('[aria-label="配置名称"]', '机房')
  await click('保存')
  await click('删除')
  expect(api.deletePreset).not.toHaveBeenCalled()
  await click('确认删除')
  expect(api.deletePreset).toHaveBeenCalledWith(2, 1)
})

it('导出后重新导入得到等价配置，重名自动编号', async () => {
  await type('[aria-label="配置名称"]', '机房')
  await click('保存')
  await click('导出')
  const text = root.querySelector('textarea')!.value
  expect(JSON.parse(text)).toEqual({ name: '机房', plugin: 'p', action: 'a', input: { x: 1 } })
  await click('关闭')
  await click('导入')
  await type('textarea', text)
  await click('确认导入')
  const { name, input } = stored.at(-1)!
  expect([name, input]).toEqual(['机房 (2)', { x: 1 }])
  for (const [bad, why] of [
    ['{', '不是有效的配置'],
    ['{"name":"x","plugin":"p","action":"b","input":{}}', '属于其他动作'],
  ]) {
    await click('导入')
    await type('textarea', bad)
    await click('确认导入')
    expect(root.querySelector('dialog')!.textContent).toContain(why)
  }
})
it('删除失焦取消确认，载入时重新核对配置所属动作', async () => {
  await type('[aria-label="配置名称"]', '机房')
  await click('保存')
  await click('删除')
  Array.from(root.querySelectorAll('button'))
    .find((b) => b.textContent?.trim() === '确认删除')!
    .dispatchEvent(new Event('blur'))
  await flush()
  expect(root.textContent).not.toContain('确认删除')
  api.preset.mockResolvedValueOnce(stored[0])
  await click('载入')
  expect(root.textContent).toContain('已存配置不存在或不适用于此动作')
  expect(loaded).not.toHaveBeenCalled()
})
it('复制导出内容，拒绝访问时选中全部并提示快捷键', async () => {
  const writeText = vi.fn().mockResolvedValueOnce(undefined).mockRejectedValueOnce(new Error())
  vi.stubGlobal('navigator', { clipboard: { writeText } })
  try {
    await type('[aria-label="配置名称"]', '机房')
    await click('保存')
    await click('导出')
    await click('复制')
    const area = root.querySelector('textarea')!
    expect(writeText).toHaveBeenCalledWith(area.value)
    expect(root.textContent).toContain('已复制')
    await click('复制')
    expect(root.textContent).toContain('无法自动复制，内容已选中')
    expect(area.selectionEnd - area.selectionStart).toBe(area.value.length)
  } finally {
    vi.unstubAllGlobals()
  }
})
it('导入文件后保留服务返回的字段路径和提示', async () => {
  await click('导入')
  const file = root.querySelector('[aria-label="选择配置文件"]')!
  const text = JSON.stringify({ plugin: 'p', action: 'a', name: '导入项', input: {} })
  Object.defineProperty(file, 'files', { value: [{ text: async () => text }] })
  file.dispatchEvent(new Event('change'))
  await flush()
  expect(root.querySelector('textarea')!.value).toBe(text)
  api.createPreset.mockRejectedValueOnce(new ApiError(422, 'invalid_input', '缺少字段', '/input/x'))
  await click('确认导入')
  expect(root.textContent).toContain('/input/x 缺少字段')
})
