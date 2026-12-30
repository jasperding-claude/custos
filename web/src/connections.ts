import { ApiError, type Plugin, type Saved, type Schema } from './api'
import { object } from './schema'

/** 将连接 schema 拆成普通字段和敏感字段。敏感字段只能是顶层字符串。 */
export function split(schema: Schema) {
  const entries = Object.entries(schema.properties ?? {})
  const secrets = entries
    .filter(([, s]) => s.writeOnly)
    .map(([key, s]) => ({
      key,
      title: s.title ?? key,
      description: s.description,
      required: schema.required?.includes(key) ?? false,
    }))
  const names = new Set(secrets.map((s) => s.key))
  const plain: Schema = {
    ...schema,
    properties: Object.fromEntries(entries.filter(([k]) => !names.has(k))),
    required: schema.required?.filter((k) => !names.has(k)),
  }
  return { plain, secrets }
}

/** 不含仅用于预览的动作，它们随对应的危险动作执行。 */
export function visible(plugin: Plugin) {
  const previews = new Set(plugin.actions.map((a) => a.preview))
  return plugin.actions.filter((a) => !previews.has(a.id) && a.id !== plugin.metrics)
}

/** 按 schema 的顺序摘要必填字段，便于辨认连接。 */
export function brief(c: Saved, plugin?: Plugin) {
  const required = plugin?.connection?.schema.required ?? []
  return required
    .filter((k) => object(c.config) && c.config[k] !== undefined)
    .map((k) => String(c.config[k]))
    .join(' · ')
}

/** 把服务返回的错误转为说明，path 为出错字段。 */
export function explain(e: unknown): string {
  if (!(e instanceof ApiError)) return String(e)
  if (e.code === 'connection_referenced') {
    const parts = []
    if (e.data.tasks?.length)
      parts.push('未结束的任务 ' + e.data.tasks.map((id) => '#' + id).join('、'))
    if (e.data.presets?.length) parts.push(e.data.presets.length + ' 个已存配置')
    return '不能删除，仍在使用此连接：' + parts.join('，')
  }
  if (e.code === 'confirmation_required')
    return (
      {
        name: '名称不一致',
        preview_expired: '预览已超过 10 分钟，请重新预览',
        preview_used: '此预览已经使用过，请重新预览',
        preview_connection_version: '连接在预览后被修改，请重新预览',
      }[e.data.detail ?? ''] ?? '预览已失效，请重新预览'
    )
  return e.message + (e.rule ? '（' + e.rule + '）' : '')
}

export const environments = { production: '生产环境', test: '测试环境' }

export function address(c: Saved) {
  const { host, port, user } = c.config
  if (!host) return c.name
  return (user ? user + '@' : '') + host + (port ? ':' + port : '')
}

export function marker(c: Saved) {
  if (c.rotation_task)
    return { icon: '◆', label: c.rotation_active ? '正在修改密码' : '密码待确认', tone: 'warn' }
  const state = c.last_test?.current && c.last_test.state
  if (state === 'succeeded') return { icon: '●', label: '测试成功', tone: 'ok' }
  if (state === 'failed') return { icon: '■', label: '测试失败', tone: 'error' }
  if (state) return { icon: '◆', label: '测试未成功', tone: 'warn' }
  return { icon: '○', label: '尚未测试', tone: 'muted' }
}
