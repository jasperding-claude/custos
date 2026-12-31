import { execFileSync } from 'node:child_process'
import { readFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)))
const FLOOR = 'scripts/coverage-floor.json'
const SLACK = 0.2
const EXCLUDED = [
  /(^|\/)(tests|examples|benches)\//,
  /(^|\/)(tests|build)\.rs$/,
  /\.test\.ts$/,
  /^crates\/custos-test-mysql\//,
]

export function parseLcov(text, resolve = (name) => name) {
  const files = new Map()
  let lines
  for (const row of text.split('\n')) {
    if (row.startsWith('SF:')) {
      const name = resolve(row.slice(3).trim())
      if (!files.has(name)) files.set(name, new Map())
      lines = files.get(name)
    } else if (row.startsWith('DA:')) {
      const [line, hits] = row.slice(3).split(',').map(Number)
      lines.set(line, Math.max(lines.get(line) ?? 0, hits))
    }
  }
  for (const name of files.keys()) if (EXCLUDED.some((p) => p.test(name))) files.delete(name)
  return files
}

export function parseDiff(text) {
  const changed = new Map()
  let lines
  for (const row of text.split('\n')) {
    if (row.startsWith('+++ ')) {
      lines = new Set()
      if (row.startsWith('+++ b/')) changed.set(row.slice(6), lines)
    }
    const hunk = /^@@ -\S+ \+(\d+)(?:,(\d+))? @@/.exec(row)
    if (hunk) for (let i = 0; i < Number(hunk[2] ?? 1); i++) lines.add(Number(hunk[1]) + i)
  }
  return changed
}

export function evaluate(files, { floor, previous = 0, changed = new Map() }) {
  const problems = []
  let covered = 0
  let count = 0
  for (const [name, lines] of files) {
    const missed = []
    for (const [line, hits] of lines) {
      count++
      if (hits) covered++
      else if (changed.get(name)?.has(line)) missed.push(line)
    }
    if (missed.length) problems.push(`${name}: 改动的行没有测试覆盖 ${missed.join(', ')}`)
  }
  const percent = count ? (100 * covered) / count : 0
  if (percent < floor) problems.push(`总体 ${percent.toFixed(2)}% 低于门槛 ${floor}%`)
  if (floor < previous) problems.push(`门槛只升不降：${previous}% → ${floor}%`)
  const next = Math.floor((percent - SLACK) * 10) / 10
  return { percent, problems, next: percent === 100 ? 100 : Math.max(floor, next) }
}

function git(...args) {
  return execFileSync('git', args, { cwd: root, encoding: 'utf8', maxBuffer: 1 << 28 })
}

function previousFloor(base) {
  try {
    return JSON.parse(
      execFileSync('git', ['show', `${base}:${FLOOR}`], { cwd: root, stdio: 'pipe' }),
    )
  } catch {
    return undefined
  }
}

function main(kind, report, base) {
  const directory = kind === 'frontend' ? path.join(root, 'web') : root
  const files = parseLcov(readFileSync(report, 'utf8'), (name) =>
    path.relative(root, path.resolve(directory, name)).replaceAll('\\', '/'),
  )
  const floor = JSON.parse(readFileSync(path.join(root, FLOOR), 'utf8'))[kind]
  const previous = base && previousFloor(base)
  const result = evaluate(files, {
    floor,
    previous: previous?.[kind],
    changed: previous && parseDiff(git('diff', '--unified=0', `${base}...HEAD`)),
  })
  console.log(`${kind} 行覆盖率 ${result.percent.toFixed(2)}%，门槛 ${floor}%，目标 100%`)
  if (result.next > floor) console.log(`门槛可提高到 ${result.next}%（${FLOOR}）`)
  for (const problem of result.problems) console.error(problem)
  if (result.problems.length) process.exitCode = 1
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) main(...process.argv.slice(2))
