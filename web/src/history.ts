import type { Entry, Transport } from './api'
export const capacity = 1000
export function merge(old: Entry[], batch: Entry[]) {
  const map = new Map(old.map((e) => [e.id, e]))
  for (const e of batch) map.set(e.id, e)
  return {
    items: Array.from(map.values())
      .sort((a, b) => a.id - b.id)
      .slice(-capacity),
    trimmed: map.size > capacity,
  }
}
// 只有正序接口。小任务直接翻页，大任务按全局 ID 倍增探测，再二分定位尾页。
// next 为空表示该游标之后最多还有一页，允许不同任务的 ID 交错。
export async function recent(api: Transport, id: number, valid: () => boolean) {
  async function page(after: number, limit = 100) {
    if (!valid()) throw new Error('Stale request')
    return api.history(id, after, limit)
  }
  const first = await page(0)
  if (!first.next) return { items: first.items, trimmed: false }
  const second = await page(first.next)
  if (!second.next)
    return { items: first.items.concat(second.items), trimmed: false }
  let lo = first.next,
    hi = second.next + 100
  while ((await page(hi, 1)).items.length) {
    if (hi >= Number.MAX_SAFE_INTEGER) throw new Error('事件编号超出可查询范围')
    hi = Math.min(Number.MAX_SAFE_INTEGER, hi + Math.max(100, hi - first.next))
  }
  // lo 之后多于一页，hi 之后至多一页。
  while (hi - lo > 1) {
    const mid = lo + Math.floor((hi - lo) / 2)
    if ((await page(mid)).next) lo = mid
    else hi = mid
  }
  const tail = await page(hi)
  return { items: tail.items, trimmed: true }
}
