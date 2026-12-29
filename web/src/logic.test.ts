import { parse } from 'smol-toml'
import { it, expect } from 'vitest'
import { pretty, decode, type Entry, type Schema } from './api'
import { merge, recent } from './history'
import { http } from './http'
import { initial, prepare, supported, validate } from './schema'
import tcp from '../../plugins/netdiag/schemas/tcp_check.json'
it('对象数组初始化、逐行校验、数值上下限', () => {
  expect(supported(tcp)).toBe(true)
  const values = initial(tcp) as { targets: unknown[]; timeout_ms: number }
  expect(values.timeout_ms).toBe(3000)
  expect(values.targets).toHaveLength(1)
  values.targets.push({ host: 'a', port: '65536' })
  const errors = {}
  validate(tcp, values, errors)
  expect(errors).toEqual({
    '/targets/0/host': '请填写此项',
    '/targets/0/port': '请填写此项',
    '/targets/1/port': '最大值 65535',
  })
})
it('枚举、布尔、数字、字符串数组、可选空值和指针转义', () => {
  const schema: Schema = {
    type: 'object',
    properties: {
      flag: { type: 'boolean', default: false },
      mode: { enum: [0, 1], default: 0 },
      number: { type: 'number' },
      big: { type: 'integer' },
      empty: { type: 'string' },
      'a/b~': { type: 'array', items: { type: 'string', maxLength: 1 } },
    },
  }
  expect(supported(schema)).toBe(true)
  const values = {
    ...(initial(schema) as object),
    number: '0.1234567890123456789',
    big: '9007199254740993',
    empty: '',
    'a/b~': ['🙂'],
  }
  const errors = {}
  const raw = pretty(validate(schema, values, errors))
  expect(errors).toEqual({})
  expect(raw).toContain('9007199254740993')
  expect(raw).toContain('0.1234567890123456789')
  expect(raw).not.toContain('empty')
  expect(JSON.parse(raw)).toMatchObject({ flag: false, mode: 0 })
  expect(pretty(decode(raw))).toBe(raw)
  validate(schema, { big: '1.2', number: '0xff', 'a/b~': ['xx'] }, errors)
  expect(Object.keys(errors)).toEqual(['/number', '/big', '/a~1b~0/0'])
})
it('未知结构与未知输入保留为 JSON', () => {
  expect(supported({ type: 'object', properties: {} }, { x: 1 })).toBe(false)
  for (const child of [
    { type: 'array', items: { type: 'number' } },
    { type: 'object' },
    { type: 'string', format: 'custos-topology' },
    { oneOf: [], type: 'string' },
  ])
    expect(supported({ type: 'object', properties: { x: child } })).toBe(false)
})
it.each([0, 110, 201, 50000])(
  '稀疏历史 %i 条，分页定位尾部、限量去重',
  async (n) => {
    const entries = Array.from(
      { length: n },
      (_, i) => ({ id: i * 13 + 20 }) as Entry,
    )
    let read = 0
    const result = await recent(
      {
        ...http,
        async history(_, after, limit) {
          const rest = entries.filter((e) => e.id > after)
          const items = rest.slice(0, limit)
          read += items.length
          return { items, next: rest.length > limit ? items.at(-1)!.id : null }
        },
      },
      1,
      () => true,
    )
    expect(result.items).toEqual(n > 200 ? entries.slice(-100) : entries)
    expect(result.trimmed).toBe(n > 200)
    expect(read).toBeLessThan(3000)
    expect(merge(entries.slice().reverse(), result.items).items).toEqual(
      entries.slice(-1000),
    )
  },
)
it('再次执行保留原值和省略的字段，未知结构降级不丢参数', () => {
  const schema: Schema = {
    type: 'object',
    properties: {
      n: { type: 'integer', default: 4 },
      address: { type: 'string' },
    },
  }
  const seed = { address: 'localhost' }
  expect(pretty(prepare(schema, seed).value)).toBe(pretty(seed))
  const old = { ...seed, legacy: 42 }
  expect(prepare(schema, old)).toEqual({ raw: true, value: pretty(old) })
  expect(
    prepare(
      {
        ...schema,
        properties: { ...schema.properties, extra: { type: 'object' } },
      },
      seed,
    ),
  ).toEqual({ raw: true, value: pretty(seed) })
})
it('真实插件的所有输入定义均可生成字段', () => {
  const manifests = import.meta.glob<string>('../../plugins/*/plugin.toml', {
    query: '?raw', eager: true, import: 'default',
  })
  const schemas = import.meta.glob<Schema>('../../plugins/*/**/*.json', {
    eager: true, import: 'default',
  })
  expect(Object.keys(manifests).length).toBeGreaterThan(0)
  for (const [file, source] of Object.entries(manifests)) {
    const { actions } = parse(source)
    if (!Array.isArray(actions) || !actions.length) throw new Error(file)
    for (const action of actions) {
      if (typeof action !== 'object' || !('input_schema' in action) ||
          typeof action.input_schema !== 'string') throw new Error(file)
      const path = file.replace(/plugin\.toml$/, action.input_schema)
      expect(schemas[path], path).toBeDefined()
      expect(supported(schemas[path]), path).toBe(true)
    }
  }
})
it('网络图字段从仅含本机开始，提交前检查', () => {
  const schema: Schema = {
    type: 'object',
    properties: { g: { type: 'object', format: 'custos-topology' } },
    required: ['g'],
  }
  const { raw, value } = prepare(schema)
  expect(raw).toBe(false)
  const errors: Record<string, string> = {}
  validate(schema, value, errors)
  expect(errors['/g']).toContain('连线')
  const g = {
    nodes: [{ id: 'a', kind: 'local' }, { id: 'b', address: 'b.test' }],
    edges: [{ id: '1', source: 'a', target: 'b', port: 1 }],
  }
  const good: Record<string, string> = {}
  expect(validate(schema, { g }, good)).toEqual({ g })
  expect(good).toEqual({})
  // 结构不完整的旧数据仍可用 JSON 修改。
  expect(prepare(schema, { g: { nodes: [] } }).raw).toBe(true)
})
