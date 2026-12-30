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
  writeOnly?: boolean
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
  implements?: string | null
  id: string
  title: string
  risk: 'safe' | 'caution' | 'dangerous'
  mobile: boolean
  connection?: boolean
  preview?: string | null
  result_view: string
  input_schema: Schema
}
export interface View {
  id: string
  title: string
  action: string
  refresh: number
}
export interface ViewResult {
  output: unknown
  events: Omit<Entry, 'id' | 'task_id'>[]
  truncated: boolean
}
export interface Plugin {
  metrics?: string | null
  views?: View[]
  id: string
  name: string
  version: string
  actions: Action[]
  connection?: { schema: Schema; test: string } | null
}
export interface Catalog {
  plugins: Plugin[]
  errors: { path: string; message: string; code: string }[]
}
export interface Summary {
  id: number
  connection_id?: number | null
  connection_name?: string | null
  plugin: string
  plugin_version: string
  action: string
  state: string
  created_at: number
  started_at: number | null
  ended_at: number | null
}
export interface Task extends Summary {
  backup_before?: number
  input: unknown
  result: unknown
  error_code: string | null
  error_message: string | null
}
export interface PresetSummary {
  id: number
  connection_id?: number | null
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
/** 已保存的连接。secrets 只有已设置的字段名，内容从不返回。 */
export type Environment = 'production' | 'test'
export type CredentialSide = 'current' | 'staged'
export interface Saved {
  metrics_enabled?: boolean
  rotation_task?: number | null
  rotation_active?: boolean
  environment: Environment
  id: number
  name: string
  plugin: string
  version: number
  config: Record<string, unknown>
  secrets: string[]
  last_test: {
    task_id: number
    state: string
    at: number
    /** 测试之后连接没有修改过。 */
    current: boolean
  } | null
}
export interface Draft {
  metrics_enabled?: boolean
  environment: Environment
  name: string
  plugin: string
  config: unknown
  /** 缺少的字段保持原值，null 表示清除。 */
  secrets: Record<string, string | null>
}
export interface Confirm {
  name: string
  preview_task: number
}
export interface AuditEntry {
  id: number
  created_at: number
  source: string
  event: string
  plugin: string | null
  action: string | null
  connection_id: number | null
  connection_name: string | null
  task_id: number | null
  risk: string | null
  result: string
  detail: string
}
export interface AuditFilter {
  before?: number
  connection_id?: number
  action?: string
  event?: string
  from?: number
  to?: number
}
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
export interface Series {
  id: string
  title: string
  unit: string
  max: number | null
  points: [number, number | null, boolean][]
}
export interface History {
  now: number
  waiting_unlock: boolean
  auth_failed: boolean
  failed: boolean
  series: Series[]
}
export interface Transport {
  metrics(id: number, hours: number, signal: AbortSignal): Promise<History>
  backups(
    before?: number,
    connection?: number,
    status?: string,
  ): Promise<Page<Backup>>
  backup(id: number): Promise<Backup>
  patchBackup(
    id: number,
    version: number,
    changes: { note?: string; locked?: boolean },
  ): Promise<Backup>
  deleteBackup(id: number, name: string): Promise<void>
  verifyBackup(id: number): Promise<Task>
  download(id: number, index: number, signal: AbortSignal): Promise<string>
  schedules(): Promise<{ items: Schedule[] }>
  previewSchedule(cron: string, zone: string): Promise<RulePreview>
  createSchedule(
    plugin: string,
    action: string,
    values: ScheduleInput,
  ): Promise<Schedule>
  updateSchedule(
    id: number,
    version: number,
    values: ScheduleInput,
  ): Promise<Schedule>
  deleteSchedule(id: number, version: number): Promise<void>
  runSchedule(id: number): Promise<Task>
  runs(id: number, before?: number): Promise<Page<ScheduleRun>>
  view(
    plugin: string,
    view: string,
    connection: number,
    input: unknown,
    signal: AbortSignal,
  ): Promise<ViewResult>
  plugins(): Promise<Catalog>
  tasks(
    before?: number,
    connection?: number,
  ): Promise<Page<Summary> & { running?: number; queued?: number }>
  task(id: number): Promise<Task>
  create(
    plugin: string,
    action: string,
    input: unknown,
    connection?: number,
    confirm?: Confirm,
  ): Promise<Task>
  cancel(id: number): Promise<void>
  history(id: number, after: number, limit: number): Promise<Page<Entry>>
  presets(): Promise<{ items: PresetSummary[] }>
  preset(id: number): Promise<Preset>
  createPreset(content: PresetContent, connection?: number): Promise<Preset>
  updatePreset(
    id: number,
    version: number,
    name: string,
    input: unknown,
    connection?: number,
  ): Promise<Preset>
  deletePreset(id: number, version: number): Promise<void>
  connections(): Promise<{ items: Saved[] }>
  connection(id: number): Promise<Saved>
  createConnection(draft: Draft): Promise<Saved>
  updateConnection(id: number, version: number, draft: Draft): Promise<Saved>
  deleteConnection(id: number, version: number): Promise<void>
  /** 测试已保存的连接。 */
  testConnection(id: number, side?: CredentialSide): Promise<Task>
  rotate(
    id: number,
    secrets: Record<string, string>,
    input: unknown,
    confirm: Confirm,
  ): Promise<Task>
  resolveRotation(id: number, side: CredentialSide, version: number): Promise<Saved>
  /** 测试尚未保存的内容。带 id 时，未填写的敏感字段取自该连接。 */
  testDraft(draft: Omit<Draft, 'environment'>, id?: number): Promise<Task>
  audit(filter: AuditFilter): Promise<Page<AuditEntry>>
  subscribe(observer: Observer): () => void
}
export class ApiError extends Error {
  constructor(
    public status: number,
    public code: string,
    message: string,
    public path?: string,
    public rule?: string,
    /** 服务返回的其余内容，因错误码而异。 */
    public data: { detail?: string; tasks?: number[]; presets?: number[] } = {},
  ) {
    super(status === 401 ? '令牌无效，请重启服务并刷新' : message)
  }
}

export interface Backup {
  id: number
  plugin: string
  action: string
  connection_id: number | null
  connection_name: string
  current_connection_name: string | null
  created_at: number
  size: number
  files: { path: string; size: number; sha256: string }[]
  summary: unknown
  verified: boolean
  verified_at: number
  tested_at: number | null
  status: string
  source: string
  schedule_name: string | null
  schedule_id: number | null
  retain_until: number | null
  locked: boolean
  version: number
  note: string
  directory?: string
  encrypted: boolean
}
export interface ScheduleRun {
  id: number
  kind: string
  outcome: string
  scheduled_at: number
  until_at: number | null
  created_at: number
  task_id: number | null
  state: string | null
  detail: string | null
}
export interface ScheduleInput {
  name: string
  connection_id: number | null
  input: unknown
  cron: string
  zone: string
  enabled: boolean
  catch_up: boolean
  keep_count: number | null
  keep_days: number | null
}
export interface Schedule extends ScheduleInput {
  id: number
  plugin: string
  action: string
  version: number
  description: string
  next_at: number | null
  problem: { code: string; message: string } | null
  failures: number
  connection_name: string | null
  last_run: ScheduleRun | null
  updated_at: number
}
export interface RulePreview {
  description: string
  zone: string
  next: number[]
}
