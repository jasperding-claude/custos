import { pathToFileURL } from 'node:url'

const LIMIT = 24

export function decide(run, jobs) {
  if (!run || run.status !== 'completed') return { reason: 'CI 尚未完成' }
  const job = jobs.find((j) => j.name === 'test-macos')
  if (!job) return { reason: '本次没有 macOS 测试' }
  if (job.runner_name || !['cancelled', 'abandoned'].includes(job.conclusion))
    return { reason: `macOS 测试结果：${job.conclusion}` }
  if (run.run_attempt >= LIMIT) return { reason: `已尝试 ${run.run_attempt} 次，不再重试` }
  return { job: job.id, reason: `第 ${run.run_attempt} 次没有分到机器，重新排队` }
}

async function main() {
  const api = async (path, method = 'GET') => {
    const url = `https://api.github.com/repos/${process.env.GITHUB_REPOSITORY}/actions/${path}`
    const response = await fetch(url, {
      method,
      headers: {
        authorization: 'Bearer ' + process.env.GITHUB_TOKEN,
        accept: 'application/vnd.github+json',
      },
    })
    if (!response.ok) throw new Error(`${path}: HTTP ${response.status}`)
    return method === 'GET' ? response.json() : undefined
  }
  const { workflow_runs: runs } = await api(
    'workflows/ci.yml/runs?branch=main&event=push&per_page=1',
  )
  const jobs = runs[0] ? (await api(`runs/${runs[0].id}/jobs?per_page=100`)).jobs : []
  const { job, reason } = decide(runs[0], jobs)
  console.log(reason)
  if (job) await api(`jobs/${job}/rerun`, 'POST')
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main()
