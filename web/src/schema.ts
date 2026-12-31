import { compareNumber, isNumber, isLosslessNumber, LosslessNumber } from 'lossless-json'
import { pretty, type Schema } from './api'
import { isGraph, problems, type Graph } from './topology'
export const isTopology = (s: Schema) => s?.type === 'object' && s.format === 'custos-topology'
export type Fields = Record<string, unknown>
export function object(v: unknown): v is Fields {
  return !!v && typeof v === 'object' && !Array.isArray(v) && !isLosslessNumber(v)
}
export const pointer = (base: string, key: string | number) =>
  base + '/' + String(key).replaceAll('~', '~0').replaceAll('/', '~1')
export function supported(s: Schema, value?: unknown, depth = 0): boolean {
  if (isTopology(s)) return (depth === 0 || depth === 1) && (value === undefined || isGraph(value))
  if (s?.format === 'custos-backup' && s.type === 'integer') {
    const { format: _, ...rest } = s
    return depth === 1 && supported(rest, value, depth)
  }
  if (
    !s ||
    typeof s !== 'object' ||
    Object.keys(s).some(
      (k) =>
        !'$schema type title description properties additionalProperties required items default enum minimum maximum minLength maxLength minItems maxItems'
          .split(' ')
          .includes(k),
    )
  )
    return false
  if (object(s.additionalProperties)) return false
  if (s.enum)
    return (
      depth > 0 &&
      s.enum.every(
        (x) => ['string', 'number', 'boolean'].includes(typeof x) || isLosslessNumber(x),
      ) &&
      (value === undefined || s.enum.some((x) => pretty(x) === pretty(value)))
    )
  if (s.type === 'object') {
    const props = s.properties
    return (
      !!props &&
      (!s.required || s.required.every((k) => Object.hasOwn(props, k))) &&
      (depth === 0 || depth === 2) &&
      (value === undefined ||
        (object(value) && Object.keys(value).every((k) => Object.hasOwn(props, k)))) &&
      Object.entries(props).every(([k, child]) =>
        supported(child, object(value) ? value[k] : undefined, depth + 1),
      )
    )
  }
  return supportedField(s, value, depth)
}
export function initial(s: Schema, v?: unknown, defaults = true, required = true): unknown {
  if (defaults && v === undefined) v = s.default
  if (isTopology(s))
    return (
      v ??
      ({
        nodes: [{ id: 'local', label: '本机', kind: 'local' }],
        edges: [],
      } satisfies Graph)
    )
  if (s.type === 'object' && s.properties)
    return Object.fromEntries(
      Object.entries(s.properties).map(([k, c]) => [
        k,
        initial(
          c,
          object(v) && Object.hasOwn(v, k) ? v[k] : undefined,
          defaults,
          s.required?.includes(k) ?? false,
        ),
      ]),
    )
  if (s.type === 'array' && s.items) {
    const rows = Array.isArray(v) ? v : required && s.minItems ? [undefined] : []
    return rows.map((x) => initial(s.items!, x, defaults))
  }
  return v
}
export function prepare(s: Schema, seed?: unknown) {
  if (supported(s, seed)) return { raw: false, value: initial(s, seed, seed === undefined) }
  const fallback =
    seed !== undefined
      ? seed
      : s?.default !== undefined
        ? s.default
        : s?.type === 'object' && s.properties
          ? initial(s)
          : {}
  return { raw: true, value: pretty(fallback) }
}
export function validate(
  s: Schema,
  v: unknown,
  errors: Record<string, string>,
  path = '',
  required = true,
): unknown {
  if (v === undefined || v === null || v === '' || (Array.isArray(v) && !v.length && !required)) {
    if (required) errors[path] = '请填写此项'
    return undefined
  }
  if (isTopology(s)) {
    const found = isGraph(v) ? Object.values(problems(v)) : ['网络图结构不正确']
    if (found.length) errors[path] = found[0]
    return v
  }
  if (s.type === 'object' && object(v)) {
    return validateObject(s, v, errors, path)
  }
  if (Array.isArray(v) && s.items) {
    if (v.length < (s.minItems ?? 0) || v.length > (s.maxItems ?? Infinity))
      errors[path] = '行数超出限制'
    return v.map((x, i) => validate(s.items!, x, errors, pointer(path, i)))
  }
  if (s.type === 'integer' || s.type === 'number') {
    return validateNumber(s, v, errors, path)
  }
  if (typeof v === 'string') {
    const len = Array.from(v).length
    if (len < (s.minLength ?? 0) || len > (s.maxLength ?? Infinity)) errors[path] = '长度超出限制'
  }
  return v
}

function validateNumber(s: Schema, v: unknown, errors: Record<string, string>, path: string) {
  const n = String(v)
  if (!isNumber(n) || (s.type === 'integer' && !/^-?\d+$/.test(n))) {
    errors[path] = s.type === 'integer' ? '请输入整数' : '请输入数字'
    return
  }
  if (s.minimum !== undefined && compareNumber(n, String(s.minimum)) < 0)
    errors[path] = '最小值 ' + s.minimum
  if (s.maximum !== undefined && compareNumber(n, String(s.maximum)) > 0)
    errors[path] = '最大值 ' + s.maximum
  return new LosslessNumber(n)
}

function supportedField(s: Schema, value: unknown, depth: number): boolean {
  if (!depth) return false
  if (s.type === 'array') {
    const child = s.items
    return (
      depth === 1 &&
      !!child &&
      ['string', 'object'].includes(child.type ?? '') &&
      supported(child, undefined, 2) &&
      (value === undefined || (Array.isArray(value) && value.every((v) => supported(child, v, 2))))
    )
  }
  if (s.type === 'number' || s.type === 'integer')
    return value === undefined || typeof value === 'number' || isLosslessNumber(value)
  return (
    (s.type === 'string' || s.type === 'boolean') &&
    (value === undefined || typeof value === s.type)
  )
}

function validateObject(s: Schema, v: Fields, errors: Record<string, string>, path: string) {
  const out: Fields = Object.create(null)
  for (const [key, child] of Object.entries(s.properties ?? {})) {
    const x = validate(
      child,
      v[key],
      errors,
      pointer(path, key),
      s.required?.includes(key) ?? false,
    )
    if (x !== undefined) out[key] = x
  }
  return out
}
