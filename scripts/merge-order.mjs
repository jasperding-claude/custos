import { pathToFileURL } from 'node:url'

export function decide({ number, base, behind }, open) {
  const earlier = open
    .map((p) => p.number)
    .filter((n) => n < number)
    .sort((a, b) => a - b)
  if (base !== 'main') return { state: 'failure', description: '目标分支必须是 main' }
  if (earlier.length) {
    const list = earlier.slice(0, 5).map((n) => '#' + n)
    if (earlier.length > list.length) list.push('等')
    return { state: 'failure', description: '前面的 PR 还没有合并：' + list.join('、') }
  }
  if (behind) return { state: 'failure', description: `落后 main ${behind} 个提交，请先更新分支` }
  return { state: 'success', description: '可以按顺序合并' }
}

async function main() {
  const repo = process.env.GITHUB_REPOSITORY
  async function api(path, body) {
    const response = await fetch(`https://api.github.com/repos/${repo}/${path}`, {
      method: body ? 'POST' : 'GET',
      headers: {
        authorization: 'Bearer ' + process.env.GITHUB_TOKEN,
        accept: 'application/vnd.github+json',
      },
      body: body && JSON.stringify(body),
    })
    if (!response.ok) throw new Error(`${path}: HTTP ${response.status}`)
    return response.json()
  }
  const open = []
  for (let page = 1; ; page++) {
    const items = await api(`pulls?state=open&per_page=100&page=${page}`)
    open.push(...items)
    if (items.length < 100) break
  }
  for (const { number, base, head } of open) {
    const { behind_by: behind } = await api(`compare/main...${head.sha}`)
    const status = decide({ number, base: base.ref, behind }, open)
    await api(`statuses/${head.sha}`, { context: 'merge-order', ...status })
    console.log(`#${number} ${status.state} ${status.description}`)
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main()
