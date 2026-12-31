import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import { defineStore, storeToRefs } from 'pinia'
import type { Backup, Plugin, Schedule, Summary } from './api'
import { ApiError } from './api'
import { explain } from './connections'
import { useSession, labels } from './session'
import { useTab, useWorkspace } from './workspace'

export const create = 'backup.create/v1',
  restore = 'backup.restore/v1',
  verify = 'backup.verify/v1'
export function capable(plugin?: Plugin) {
  return plugin?.actions.some((a) => a.implements === create)
}
export const statuses: Record<string, string> = {
  available: '已校验',
  missing: '文件缺失',
  corrupt: '校验失败',
  unavailable: '目录不可用',
  deleting: '删除中',
}
export const usable = (b: Backup) => b.status === 'available' && b.verified
export function status(b: Backup) {
  if (usable(b) && b.tested_at) return '已恢复验证'
  if (b.status === 'available' && !b.verified) return '校验失败'
  return statuses[b.status] ?? '状态未知'
}
export function source(b: Backup) {
  if (b.source === 'schedule') return '计划 · ' + (b.schedule_name ?? '#' + b.schedule_id)
  return b.source === 'before_change' ? '执行前自动' : b.source === 'manual' ? '手工' : b.source
}
export function size(n: number) {
  const i = Math.min(4, Math.max(0, Math.floor(Math.log2(n) / 10)))
  return (n / 1024 ** i).toFixed(i ? 1 : 0) + ' ' + ['B', 'KiB', 'MiB', 'GiB', 'TiB'][i]
}
export function stamp(n: number, zone?: string) {
  try {
    return new Intl.DateTimeFormat('sv-SE', {
      timeZone: zone,
      dateStyle: 'short',
      timeStyle: 'medium',
    }).format(n)
  } catch {
    return new Date(n).toISOString()
  }
}
export function problem(e: unknown) {
  if (e instanceof ApiError) {
    if (e.code === 'schedule_exists') return '计划名称重复，请换一个名称'
    if (['schedule_conflict', 'backup_conflict'].includes(e.code))
      return '内容已被其他人修改，请保留所填内容，关闭后重新打开再修改'
    if (e.status === 409) return explain(e) + '。请刷新并确认当前状态后重试'
  }
  return explain(e)
}
export const day = 86400000
export function health(files: Backup[], tasks: Summary[], plans: Schedule[], now: number) {
  const latest = files[0],
    attempt = tasks[0]
  const errors: string[] = [],
    warnings: string[] = []
  const last = backupStatus(latest, attempt, tasks, now, errors, warnings)
  const enabled = plans.filter((s) => s.enabled)
  if (!enabled.length) warnings.push('没有自动备份计划')
  const success = tasks.find((t) => t.state === 'succeeded')
  const savedAt =
    success && (!latest || success.id > latest.id) ? success.created_at : latest?.created_at
  const age = savedAt == null ? 0 : Math.max(0, now - savedAt)
  const onTime = enabled.some((s) => {
    const r = s.last_run
    return (
      !s.problem &&
      !s.failures &&
      s.next_at &&
      s.next_at >= now &&
      r?.kind === 'scheduled' &&
      r.state === 'succeeded' &&
      r.scheduled_at >= s.updated_at &&
      r.created_at - r.scheduled_at <= 120000
    )
  })
  if (age > 7 * day && !onTime) warnings.push('已 ' + Math.floor(age / day) + ' 天没有备份')
  for (const s of enabled) {
    const run = s.last_run
    if (
      (s.next_at && now - s.next_at > 120000) ||
      (run &&
        run.kind !== 'manual' &&
        run.scheduled_at >= s.updated_at &&
        run.state !== 'succeeded' &&
        (now - run.scheduled_at > 120000 ||
          !run.state ||
          ['failed', 'cancelled', 'interrupted'].includes(run.state) ||
          s.failures > 0))
    )
      errors.push(s.name + ' 已逾期，未按时成功备份')
  }
  const elapsed =
    age >= day
      ? Math.floor(age / day) + ' 天前'
      : age >= 3600000
        ? Math.floor(age / 3600000) + ' 小时前'
        : age >= 60000
          ? Math.floor(age / 60000) + ' 分钟前'
          : '刚刚'
  const summary = [...errors, ...warnings].join(' · ') || '可恢复'
  return {
    last,
    errors,
    warnings,
    summary,
    title: savedAt == null ? summary : '最近备份 ' + elapsed + '，' + summary,
  }
}

const useSnapshot = defineStore('backupSnapshot', () => {
  const workspace = useWorkspace(),
    session = useSession(),
    api = session.api
  const files = shallowRef<Backup[]>([]),
    tasks = shallowRef<Summary[]>([]),
    plans = shallowRef<Schedule[]>([])
  const now = ref(Date.now()),
    error = ref(''),
    ready = ref(false)
  const isCreate = (t: Summary | Schedule) =>
    workspace.plugin(t.plugin)?.actions.some((a) => a.id === t.action && a.implements === create)
  let generation = 0,
    busy = false
  let cursor: number | undefined
  async function history(n: number) {
    const known = cursor
    const fresh: Summary[] = []
    let before: number | undefined, top: number | undefined
    do {
      const page = await api.tasks(before)
      top ??= page.items[0]?.id
      for (const task of page.items) if (isCreate(task)) fresh.push(task)
      before = page.next ?? undefined
    } while (n === generation && before && (!known || before > known))
    const merged = fresh.concat(before ? tasks.value.filter((t) => t.id < before!) : [])
    const items = recentAttempts(merged)
    return { items, top: items.filter((t) => !t.ended_at).at(-1)?.id ?? top }
  }
  let fullAt = 0,
    checkedAt = 0,
    dirty = true
  async function readFiles(full: boolean, n: number) {
    const rows: Backup[] = []
    let before: number | undefined
    do {
      const page = await api.backups(before)
      rows.push(...page.items.map((b) => ({ ...b, summary: undefined })))
      before = page.next ?? undefined
    } while (full && before && n === generation)
    if (before) return rows.concat(files.value.filter((b) => b.id < before!))
    return rows
  }
  async function refresh(full = false) {
    const n = ++generation
    full ||= !ready.value || Date.now() - fullAt >= 600000
    checkedAt = Date.now()
    busy = true
    dirty = false
    try {
      const [list, schedules, records] = await Promise.all([
        readFiles(full, n),
        api.schedules(),
        history(n),
      ])
      if (n !== generation) return
      files.value = list
      plans.value = schedules.items
      if (full) fullAt = checkedAt
      const next = schedules.items
        .filter((s) => s.enabled && s.next_at && !s.problem)
        .sort((a, b) => a.next_at! - b.next_at!)[0]
      workspace.nextSchedule = next
        ? { name: next.name, next_at: next.next_at, zone: next.zone }
        : undefined
      tasks.value = records.items
      cursor = records.top
      now.value = Date.now()
      ready.value = true
      error.value = ''
    } catch (e) {
      if (n === generation) error.value = problem(e)
    } finally {
      if (n === generation) {
        busy = false
        if (dirty) poll()
      }
    }
  }
  const consumers = ref(0)
  function poll() {
    if (!consumers.value || !session.catalog || document.hidden || busy) return
    const running =
      workspace.counts?.running || workspace.counts?.queued || tasks.value.some((t) => !t.ended_at)
    if (
      dirty ||
      (ready.value && Date.now() - fullAt >= 600000) ||
      Date.now() - checkedAt >= (running ? 15000 : 60000)
    )
      void refresh()
  }
  function invalidate() {
    dirty = true
    poll()
  }
  const stop = session.listen((e) => {
    if (e.kind === 'state') invalidate()
  })
  onScopeDispose(stop)
  watch(
    () => session.reset,
    () => {
      cursor = undefined
      ready.value = false
      generation++
      busy = false
      dirty = true
    },
  )
  watch(() => session.epoch, invalidate)
  watch([consumers, () => !!session.catalog], poll)
  function changed(id: number, updated?: Backup) {
    files.value = updated
      ? files.value.map((b) => (b.id === id ? { ...updated, summary: undefined } : b))
      : files.value.filter((b) => b.id !== id)
    return refresh()
  }
  return { files, tasks, plans, ready, now, error, isCreate, refresh, changed, poll, consumers }
})
export function useBackups(connection?: number) {
  const tab = useTab(),
    snapshot = useSnapshot()
  const { ready, now, error } = storeToRefs(snapshot)
  const paused = ref(false)
  const { refresh, isCreate } = snapshot
  const files = computed(() =>
    snapshot.files.filter((b) => !connection || b.connection_id === connection),
  )
  const tasks = computed(() =>
    snapshot.tasks.filter((t) => !connection || t.connection_id === connection),
  )
  const plans = computed(() =>
    snapshot.plans.filter((s) => !connection || s.connection_id === connection),
  )
  watch(
    () => tab.refresh,
    () => refresh(true),
  )
  watch(
    () => !tab.background && !paused.value,
    (active, _, cleanup) => {
      if (!active) return
      snapshot.consumers++
      snapshot.poll()
      const timer = setInterval(snapshot.poll, 15000)
      document.addEventListener('visibilitychange', snapshot.poll)
      cleanup(() => {
        snapshot.consumers--
        clearInterval(timer)
        document.removeEventListener('visibilitychange', snapshot.poll)
      })
    },
    { immediate: true },
  )
  function report(id: number) {
    return health(
      files.value.filter((b) => b.connection_id === id),
      tasks.value.filter((t) => t.connection_id === id),
      plans.value.filter((s) => s.connection_id === id && isCreate(s)),
      now.value,
    )
  }
  return {
    files,
    plans,
    tasks,
    now,
    ready,
    error,
    paused,
    refresh,
    changed: snapshot.changed,
    report,
  }
}

function recentAttempts(merged: Summary[]) {
  const seen = new Set<number | null | undefined>(),
    saved = new Set<number | null | undefined>()
  const items = merged.filter((t) => {
    const key = t.connection_id
    const keep =
      !seen.has(key) ||
      !t.ended_at ||
      t.created_at >= Date.now() - 14 * day ||
      (t.state === 'succeeded' && !saved.has(key))
    seen.add(key)
    if (t.state === 'succeeded') saved.add(key)
    return keep
  })

  return items
}

function backupStatus(
  latest: Backup | undefined,
  attempt: Summary | undefined,
  tasks: Summary[],
  now: number,
  errors: string[],
  warnings: string[],
) {
  const last =
    attempt && (!latest || attempt.id > latest.id)
      ? stamp(attempt.created_at) + ' ' + labels[attempt.state]
      : latest
        ? stamp(latest.created_at) + ' 成功'
        : ''
  if (!latest)
    errors.push(
      !attempt
        ? '从未备份，尚无成功备份'
        : tasks.some((t) => t.state === 'succeeded')
          ? '没有留存备份'
          : '尚无成功备份',
    )
  if (latest && attempt?.state === 'succeeded' && attempt.id > latest.id)
    warnings.push('最近成功的备份已不在列表中')
  if (
    attempt &&
    (!latest || attempt.id > latest.id) &&
    ['failed', 'cancelled', 'interrupted'].includes(attempt.state)
  )
    errors.push('最近一次备份' + labels[attempt.state])
  if (latest && !usable(latest)) errors.push('最新备份' + status(latest))
  else if (latest && !latest.tested_at) warnings.push('尚未恢复验证（仅校验文件）')
  else if (latest?.tested_at && now - latest.tested_at > 30 * day)
    warnings.push('已超过 30 天未恢复验证')

  return last
}
