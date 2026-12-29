import { parse, isSafeNumber, LosslessNumber, stringify } from 'lossless-json'
export function decode(text: string) {
  return parse(text, null, (s) =>
    isSafeNumber(s) ? Number(s) : new LosslessNumber(s),
  )
}
export function pretty(v: unknown) {
  return stringify(v, null, 2) ?? ''
}
export interface Schema {
  additionalProperties?: boolean | Schema
  type?: string
  format?: string
  title?: string
  description?: string
  properties?: Record<string, Schema>
  items?: Schema
  required?: string[]
  default?: unknown
  enum?: unknown[]
  minimum?: number
  maximum?: number
  minLength?: number
  maxLength?: number
  minItems?: number
  maxItems?: number
}
export interface Action {
  id: string
  title: string
  risk: 'safe' | 'caution' | 'dangerous'
  mobile: boolean
  connection?: boolean
  result_view: string
  input_schema: Schema
}
export interface Catalog {
  plugins: { id: string; name: string; version: string; actions: Action[] }[]
  errors: { path: string; message: string; code: string }[]
}
export interface Summary {
  id: number
  plugin: string
  plugin_version: string
  action: string
  state: string
  created_at: number
  started_at: number | null
  ended_at: number | null
}
export interface Task extends Summary {
  input: unknown
  result: unknown
  error_code: string | null
  error_message: string | null
}
export interface PresetSummary {
  id: number
  name: string
  plugin: string
  action: string
  version: number
  created_at: number
  updated_at: number
}
export interface Preset extends PresetSummary {
  input: unknown
}
/** 导入导出的内容，不含编号和版本。 */
export type PresetContent = Pick<Preset, 'name' | 'plugin' | 'action' | 'input'>
export interface Entry {
  id: number
  task_id: number
  kind: string
  created_at: number
  payload: {
    message?: string
    percent?: number | null
    state?: string
    level?: string
  }
}
export interface Page<T> {
  items: T[]
  next: number | null
}
export type Connection =
  | '连接中'
  | '已连接'
  | '正在重连'
  | '令牌无效，请重启服务并刷新'
  | '游标异常，请刷新'
export interface Observer {
  event: (e: Entry) => void
  status: (s: Connection) => void
  reset: () => void
}
export interface Transport {
  plugins(): Promise<Catalog>
  tasks(before?: number): Promise<Page<Summary>>
  task(id: number): Promise<Task>
  create(plugin: string, action: string, input: unknown): Promise<Task>
  cancel(id: number): Promise<void>
  history(id: number, after: number, limit: number): Promise<Page<Entry>>
  presets(): Promise<{ items: PresetSummary[] }>
  preset(id: number): Promise<Preset>
  createPreset(content: PresetContent): Promise<Preset>
  updatePreset(
    id: number,
    version: number,
    name: string,
    input: unknown,
  ): Promise<Preset>
  deletePreset(id: number, version: number): Promise<void>
  subscribe(observer: Observer): () => void
}
export class ApiError extends Error {
  constructor(
    public status: number,
    public code: string,
    message: string,
    public path?: string,
    public rule?: string,
  ) {
    super(status === 401 ? '令牌无效，请重启服务并刷新' : message)
  }
}
