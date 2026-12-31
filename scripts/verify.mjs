// 在真实机器上验证 Custos，日志和截图打包为 verify-result.tar.gz，便于发回排查。
// 本文件负责执行、停止进程和打包；安装工具与清理文件由 verify.sh 完成。
// 由 scripts/verify.sh 调用，默认执行全部步骤：
//   ./scripts/verify.sh [--quick] [--no-ui] [--no-app] [--scan] [--keep]
//   --quick  跳过 Rust 测试
//   --no-ui  跳过界面验证（界面由 Playwright 自动操作，无需手动点击）
//   --no-app 跳过桌面 App：先用测试版自动点击 App 窗口内的界面，
//            再在 macOS 上构建正式版，检查连接、退出与重开
//   --scan   额外探测本机所在网段（会向网段内所有地址发起连接，请先确认允许）
//   --soak   连续刷新实时视图 10 分钟，确认记录与连接不累积（开发时使用）
//   --keep   保留编译产物和测试浏览器，下次运行更快
// 只读取本机信息并发起普通网络探测，不修改系统设置，不上传任何内容。
import { randomUUID } from 'node:crypto'
import { spawn, spawnSync } from 'node:child_process'
import {
  copyFileSync,
  cpSync,
  mkdtempSync,
  createWriteStream,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
} from 'node:fs'
import { createRequire } from 'node:module'
import os from 'node:os'
import path from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import { appInterface } from './verify-app.mjs'

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
process.chdir(root)
const flags = new Set(process.argv.slice(2))
for (const flag of flags)
  if (!['--quick', '--no-ui', '--no-app', '--scan', '--keep', '--soak'].includes(flag)) {
    console.error('未知参数：' + flag + '。可用：--quick --no-ui --no-app --scan --keep --soak')
    process.exit(2)
  }

const remove = (target) =>
  rmSync(target, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 })
const archive = path.join(root, 'verify-result.tar.gz')
// 验证产生的数据都放在 work 中，与日常使用的 .dev 和系统数据目录隔离。
const work = path.join(root, '.verify')
const folder = path.join(work, 'verify-result')
const target = path.resolve(process.env.CARGO_TARGET_DIR ?? 'target')
remove(folder)
remove(archive)
mkdirSync(folder, { recursive: true, mode: 0o700 })
const file = path.join(folder, 'verify.log')
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
async function until(check, seconds, what) {
  const deadline = Date.now() + seconds * 1000
  for (;;) {
    const value = await check()
    if (value) return value
    if (Date.now() > deadline) throw new Error(`${seconds} 秒内没有${what}`)
    await sleep(200)
  }
}
const output = createWriteStream(file, { mode: 0o600 })
// 与测试服务端的查找位置一致。跳过不能运行的程序，例如没有选定版本的 mise 垫片。
let foundClient
function mysqlClient() {
  if (process.env.CUSTOS_TEST_MYSQL_TOOLS)
    return path.join(process.env.CUSTOS_TEST_MYSQL_TOOLS, 'mysql')
  if (foundClient) return foundClient
  const root = path.join(os.homedir(), '.local/share/mise/installs/mysql')
  const dirs = [
    '',
    ...['mysql-client@8.4', 'mysql-client', 'mysql@8.4', 'mysql'].flatMap((name) =>
      ['/opt/homebrew/opt', '/usr/local/opt'].map((prefix) => path.join(prefix, name, 'bin')),
    ),
    '/usr/local/mysql/bin',
    ...(existsSync(root) ? readdirSync(root).map((v) => path.join(root, v, 'bin')) : []),
  ]
  foundClient = dirs
    .map((dir) => path.join(dir, 'mysql'))
    .find((p) => spawnSync(p, ['--no-defaults', '--version'], { timeout: 30000 }).status === 0)
  return foundClient ?? 'mysql'
}

// 遮盖用户名、主机名和 MAC 地址。内网 IP 是判断结果是否正确的依据，予以保留。
const secrets = [
  [os.homedir(), '~'],
  [os.userInfo().username, '<用户>'],
  [os.hostname(), '<主机>'],
].filter(([text]) => text.length > 2)
function clean(text) {
  for (const [from, to] of secrets) text = text.replaceAll(from, to)
  return text
    .replace(/配对码 \S+，端口/g, '配对码 <已遮盖>，端口')
    .replace(/\x1b\[[0-9;]*m/g, '')
    .replace(/(?<![0-9a-f:-])[0-9a-f]{1,2}([:-])(?:[0-9a-f]{1,2}\1){4}[0-9a-f]{1,2}(?![0-9a-f:-])/gi, '<MAC>')
}
const log = (text = '') => output.writableEnded || output.write(clean(text) + '\n')
function say(text) {
  console.log(text)
  log(text)
}

/** 终止子进程及其派生的全部进程，例如 cargo 启动的编译器。 */
function killGroup(child) {
  try {
    process.kill(-child.pid, 'SIGKILL')
  } catch {
    // 已全部退出。
  }
}
// 需要停止的进程，按启动的相反顺序处理。
const running = []
async function stopAll() {
  while (running.length) await running.pop()().catch((e) => log('清理：' + e.message))
}
let finishing = false
process.on('SIGINT', () => void interrupt('Ctrl-C'))
process.on('SIGTERM', () => void interrupt('终止信号'))
process.on('SIGHUP', () => void interrupt('终端关闭'))
async function interrupt(reason) {
  if (finishing) return
  say(`\n收到${reason}，正在停止并清理…`)
  results.push({ name: '验证过程', status: '失败', note: '被' + reason + '中断' })
  await finish()
}

const results = []
async function step(name, run) {
  // 已被中断：停在这里，由 finish 收尾并退出，不再启动新的进程。
  if (finishing) await new Promise(() => {})
  say('\n===== ' + name)
  const start = Date.now()
  let status, note
  try {
    const detail = await run()
    ;[status, note] = Array.isArray(detail) ? detail : ['通过', detail]
  } catch (error) {
    ;[status, note] = ['失败', error.message]
  }
  if (finishing) await new Promise(() => {})
  results.push({ name, status, note })
  const seconds = ((Date.now() - start) / 1000).toFixed(1)
  say(`----- ${status}（${seconds} 秒）${note ? '：' + note : ''}`)
}

/** 运行命令，完整输出写入日志，屏幕只显示符合 show 的行。 */
function command(program, args, { limit = 60, show, env } = {}) {
  return new Promise((resolve, reject) => {
    log('$ ' + [program, ...args].join(' '))
    const child = spawn(program, args, {
      detached: true,
      stdio: ['ignore', 'pipe', 'pipe'],
      env: { ...process.env, ...env, CARGO_TERM_COLOR: 'never' },
    })
    const lines = []
    const stop = async () => killGroup(child)
    running.push(stop)
    child.on('close', () => running.includes(stop) && running.splice(running.indexOf(stop), 1))
    for (const stream of [child.stdout, child.stderr])
      createInterface({ input: stream }).on('line', (line) => {
        lines.push(line)
        log(line)
        if (show?.test(line)) console.log(clean(line))
      })
    const timer = setTimeout(() => killGroup(child), limit * 1000)
    child.on('error', (error) => {
      clearTimeout(timer)
      reject(new Error(`无法运行 ${program}：${error.message}`))
    })
    child.on('close', (code, signal) => {
      clearTimeout(timer)
      if (signal) reject(new Error(`超过 ${limit} 秒或被终止`))
      else if (code) reject(new Error(`退出码 ${code}`))
      else resolve(lines.join('\n'))
    })
  })
}

/** 直接驱动网络诊断插件执行一个动作，返回结果或抛出错误。 */
function action(name, input, limit = 60, onProgress) {
  return new Promise((resolve, reject) => {
    const suffix = process.platform === 'win32' ? '.exe' : ''
    const child = spawn(path.join(target, 'debug', 'custos-netdiag' + suffix), {
      stdio: ['pipe', 'pipe', 'inherit'],
    })
    const send = (message) =>
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n')
    const timer = setTimeout(() => {
      child.kill('SIGKILL')
      reject(new Error(`超过 ${limit} 秒没有结果`))
    }, limit * 1000)
    child.on('error', reject)
    child.on('exit', () => reject(new Error('插件意外退出')))
    log(`动作 ${name} 输入 ${JSON.stringify(input)}`)
    let hidden = 0
    createInterface({ input: child.stdout }).on('line', (line) => {
      const message = JSON.parse(line)
      if (message.id === 1)
        send({
          id: 2,
          method: 'action.invoke',
          params: { task_id: 'v', action: name, input, connection: null },
        })
      else if (message.method === 'task.progress') onProgress?.(message.params.message)
      else if (message.method === 'task.log') {
        // 批量扫描会产生大量“关闭”记录，只统计数量。
        if (message.params.level === 'debug') hidden++
        else log(`  [${message.params.level}] ${message.params.message}`)
      } else if (message.id === 2) {
        clearTimeout(timer)
        child.removeAllListeners('exit')
        child.stdin.end()
        if (hidden) log(`  （另有 ${hidden} 条关闭或无响应的探测记录）`)
        log('结果 ' + JSON.stringify(message.result?.output ?? message.error, null, 1))
        if (message.error) reject(new Error(message.error.message))
        else resolve(message.result.output)
      }
    })
    send({
      id: 1,
      method: 'initialize',
      params: { protocol_versions: [0], core_version: '0', data_dir: work, locale: 'zh-CN' },
    })
  })
}

say('Custos 验证开始')
await step('环境信息', async () => {
  log(`系统 ${os.type()} ${os.release()} ${os.arch()}，${os.cpus().length} 核`)
  if (process.platform === 'darwin') await command('sw_vers', [])
  if (process.platform === 'linux')
    log(readFileSync('/etc/os-release', 'utf8').split('\n').slice(0, 2).join('\n'))
  await command('git', ['log', '-1', '--format=%H %cd'])
  await command('git', ['status', '--short'])
  await command('rustc', ['--version'])
  log('node ' + process.version)
})
await step('编译网络诊断插件', () =>
  command('cargo', ['build', '--locked', '-p', 'custos-netdiag'], { limit: 1800 }).then(() => ''),
)

async function verifyConnections(mode) {
  const keychain = mode === 'keychain'
  const suffix = process.platform === 'win32' ? '.exe' : ''
  await command('cargo', ['build', '--locked', '-p', 'custosd', '-p', 'custos-echo'], { limit: 1800 })
  if (finishing) return
  const data = mkdtempSync(path.join(work, 'connections-'))
  const dbPath = path.join(data, 'tasks.db')
  const runtime = path.join(data, 'runtime.json')
  const password = randomUUID()
  const replacement = randomUUID()
  let child, closed, port, token, account, cleanup

  // 不输出请求体、响应体或插件诊断，避免验证失败时将测试密码写到日志。
  async function api(route, method = 'GET', body) {
    if (finishing) throw new Error('验证中断')
    const reply = await fetch(`http://127.0.0.1:${port}/api/${route}`, {
      method,
      headers: { authorization: 'Bearer ' + token, 'content-type': 'application/json' },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(75000),
    })
    if (!reply.ok) throw new Error(`${method} ${route} 返回 ${reply.status}`)
    return reply.status === 204 ? null : reply.json()
  }

  async function start() {
    if (finishing) throw new Error('验证中断')
    child = spawn(path.join(target, 'debug', 'custosd' + suffix),
      ['--data-dir', data, '--port', '0', '--key-store', mode], { stdio: 'ignore' })
    closed = new Promise((resolve) => child.once('close', resolve))
    let failed = false
    child.on('error', () => { failed = true })
    port = await until(() => {
      if (finishing || failed || child.exitCode !== null || child.signalCode) throw new Error('服务启动失败')
      if (!existsSync(runtime)) return
      const info = JSON.parse(readFileSync(runtime, 'utf8'))
      if (info.pid === child.pid) return info.port
    }, 60, '启动连接验证服务')
    token = readFileSync(path.join(data, 'token'), 'utf8')
  }

  async function stop() {
    if (!child) return
    const proc = child
    proc.kill()
    const timer = setTimeout(() => proc.kill('SIGKILL'), 15000)
    await closed
    clearTimeout(timer)
    child = undefined
  }

  // 只清理新建数据库随机分配且事先确认不存在的账号。同步执行以免清理命令被中断处理器终止。
  function security(operation, name) {
    const { status } = spawnSync('/usr/bin/security',
      [operation + '-generic-password', '-s', 'dev.custos.master', '-a', name],
      { stdio: 'ignore', timeout: 75000 })
    if (status !== 0 && status !== 44) throw new Error('钥匙串操作失败 ' + operation + '，账号 ' + name)
    return status === 0
  }
  async function cleanData() {
    try {
      await stop()
      if (account) security('delete', account)
    } finally {
      remove(data)
    }
  }
  const dispose = () => cleanup ??= cleanData()
  running.push(dispose)
  try {
    const manifest = readFileSync('plugins/echo/plugin.toml', 'utf8')
    const version = manifest.match(/^version = "([^"]+)"/m)[1]
    const plugin = 'custos.echo'
    const dir = path.join(data, 'plugins', plugin, version)
    mkdirSync(path.join(dir, 'bin'), { recursive: true })
    copyFileSync('plugins/echo/plugin.toml', path.join(dir, 'plugin.toml'))
    cpSync('plugins/echo/schemas', path.join(dir, 'schemas'), { recursive: true })
    const binary = 'custos-echo' + suffix
    copyFileSync(path.join(target, 'debug', binary), path.join(dir, 'bin', binary))
    await start()
    if (keychain) {
      say('如弹出钥匙串授权提示，请点击“允许”。')
      const { DatabaseSync } = await import('node:sqlite')
      const db = new DatabaseSync(dbPath, { readOnly: true })
      try {
        const row = db.prepare('SELECT account FROM master_keys WHERE version=1 AND verifier IS NULL').get()
        if (!row || !/^[a-f0-9]{32}$/.test(row.account) || security('find', row.account))
          throw new Error('无法确认临时钥匙串账号为空')
        account = row.account
      } finally {
        db.close()
      }
    }
    const config = { host: 'first' }
    const saved = await api('connections', 'POST', { environment: 'production', name: 'verify', plugin, config, secrets: { password } })
    const route = 'connections/' + saved.id
    if (keychain) {
      await stop()
      await start()
    }
    async function test(host) {
      const { id } = await api(route + '/test', 'POST', {})
      const task = await until(async () => {
        const current = await api('tasks/' + id)
        return current.ended_at && current
      }, 90, '完成连接测试')
      if (task.state !== 'succeeded' || task.result?.text !== host) throw new Error('连接测试失败')
    }
    await test('first')
    if (!keychain) {
      const complete = async ({ id }) => {
        const task = await until(async () => {
          const current = await api('tasks/' + id)
          return current.ended_at && current
        }, 90, '完成备份任务')
        if (task.state !== 'succeeded') throw new Error('备份任务失败')
        return task.result
      }
      const created = await complete(await api('tasks', 'POST', {
        plugin, action: 'backup', input: {}, connection_id: saved.id,
      }))
      const item = 'backups/' + created.backup_id
      await complete(await api(item + '/verify', 'POST'))
      const file = 'http://127.0.0.1:' + port + '/api/' + item + '/files/0'
      const download = (method, headers) => fetch(file, {
        method, headers: { ...headers, authorization: 'Bearer ' + token },
        signal: AbortSignal.timeout(30000),
      })
      const head = await download('HEAD', {})
      const tag = head.headers.get('etag')
      if (!head.ok || !tag) throw new Error('备份下载缺少校验标识')
      const first = await download('GET', { range: 'bytes=0-5' })
      const rest = await download('GET', { range: 'bytes=6-', 'if-range': tag })
      if (first.status !== 206 || rest.status !== 206 ||
          (await first.text()) + (await rest.text()) !== 'Custos echo backup')
        throw new Error('备份断点续传失败')
      const locked = await api(item, 'PATCH', { version: (await api(item)).version, locked: true })
      if (!locked.locked) throw new Error('备份锁定失败')
      await api(item, 'PATCH', { version: locked.version, locked: false })
      await api(item, 'DELETE', { name: saved.name })
      if ((await api('backups')).items.length) throw new Error('备份删除失败')
      say('echo 备份、校验、断点续传、锁定和删除通过')
      // 真实时钟下自动触发，最多等待一分钟。
      const plan = await api('schedules', 'POST', {
        name: '每分钟备份', plugin, action: 'backup', input: {}, connection_id: saved.id,
        cron: '* * * * *', enabled: true, keep_count: 1,
      })
      const fired = await until(async () => {
        const { last_run: run } = await api('schedules/' + plan.id)
        return run && ['succeeded', 'failed'].includes(run.state) && run
      }, 85, '按计划触发')
      if (fired.state !== 'succeeded' || fired.kind !== 'scheduled' || fired.created_at - fired.scheduled_at > 5000)
        throw new Error('计划没有准时成功执行：' + JSON.stringify(fired))
      const { version } = await api('schedules/' + plan.id)
      await api('schedules/' + plan.id + '?version=' + version, 'DELETE')
      const { source } = await api('backups/' + fired.task_id)
      if (source !== 'schedule') throw new Error('备份来源不符')
      await api('backups/' + fired.task_id, 'DELETE', { name: saved.name })
      say('计划准时触发，延迟 ' + (fired.created_at - fired.scheduled_at) + ' 毫秒，时区 ' + plan.zone)
    }
    if (!keychain) {
      const edited = await api(route, 'PUT', {
        environment: 'test', name: 'edited', version: saved.version, config: { host: 'second' }, secrets: { password: replacement },
      })
      await test('second')
      await api(route + '?version=' + edited.version, 'DELETE')
      if ((await api('connections')).items.length) throw new Error('删除连接失败')
    }
    if (!keychain) {
      const run = async (action, confirm) => {
        const { id } = await api('tasks', 'POST', { plugin, action, input: {}, confirm })
        return until(async () => {
          const task = await api('tasks/' + id)
          return task.ended_at && task
        }, 60, '完成危险操作验证')
      }
      const preview = await run('crash_preview')
      if (preview.state !== 'succeeded') throw new Error('预览失败')
      const crash = await run('crash', { name: '异常退出', preview_task: preview.id })
      const { items } = await api('audit?action=crash')
      if (crash.error_code !== 'exited' || items.length !== 2 ||
          items[0].task_id !== crash.id || items[0].result !== 'failed' ||
          items[1].event !== 'task.created') throw new Error('确认或审计验证失败')
    }
    const audit = JSON.stringify(await api('audit'))
    if (audit.includes(password) || audit.includes(replacement)) throw new Error('审计中存在明文凭据')
    for (const ext of ['', '-wal', '-shm']) {
      if (ext && !existsSync(dbPath + ext)) continue
      const bytes = readFileSync(dbPath + ext)
      if (bytes.includes(password) || bytes.includes(replacement)) throw new Error('数据库中存在明文凭据')
    }
  } finally {
    try {
      await dispose()
    } finally {
      if (running.includes(dispose)) running.splice(running.indexOf(dispose), 1)
    }
  }
}

await step('连接与凭据（密钥文件）', () => verifyConnections('file'))
if (process.platform === 'darwin') await step('钥匙串', () => verifyConnections('keychain'))
// 测试自行启动临时服务端，数据放在系统临时目录，结束后删除。不接触已有的 MySQL。
await step('MySQL 插件', async () => {
  const text = await command(
    'cargo',
    ['test', '--locked', '-p', 'custos-mysql', '--test', 'server', '--test', 'password', '--', '--nocapture'],
    { limit: 1800, show: /panicked|^Error/ },
  )
  if (/^SKIPPED/m.test(text))
    return ['跳过', '本机没有 mysqld，可设置 CUSTOS_TEST_MYSQLD 指定其路径']
  return '服务端版本 ' + (text.match(/testing against (\S+)/)?.[1] ?? '未知')
})
for (const [title, test] of [['MySQL 备份与导出', 'backup'], ['MySQL 恢复与导入', 'restore']])
await step(title, async () => {
  const text = await command(
    'cargo',
    ['test', '--locked', '-p', 'custos-mysql', '--test', test, '--', '--nocapture'],
    { limit: 1800, show: /panicked|^Error/ },
  )
  const skipped = text.match(/^SKIPPED.*/m)?.[0]
  if (skipped)
    return ['跳过', skipped.includes('mysqld not found') ? '本机没有 mysqld' : '本机没有可用的客户端工具']
  return (
    '服务端 ' + (text.match(/testing against (\S+)/)?.[1] ?? '未知') +
    '，' + (text.match(/using (mysqldump \S+)/)?.[1] ?? '未知工具')
  )
})

let gateway
await step('本机网络', async () => {
  const { items } = await action('local_network', {})
  const value = (label) => items.find((i) => i.label === label)?.value
  gateway = value('网关')
    ?.split('，')
    .find((ip) => /^\d+\.\d+\.\d+\.\d+$/.test(ip))
  if (value('网关')?.includes('127.0.0.1')) throw new Error('回环地址被当作网关')
  if (!gateway) return ['需确认', '没有识别到 IPv4 网关']
  return `网关 ${gateway}，DNS ${value('DNS 服务器')}`
})
await step('网卡流量', async () => {
  const { rows } = await action('traffic_usage', { seconds: 3, down_mbps: 100, up_mbps: 100 })
  const busy = rows.filter((r) => typeof r.current === 'number')
  if (!busy.length) return ['需确认', '没有读到任何网卡的速率']
  if (busy.some((r) => /^lo\d*$/.test(r.interface))) throw new Error('包含了回环网卡')
  return busy.map((r) => `${r.interface} ${r.direction} ${r.average} Mbps`).join('；')
})
await step('域名解析', async () => {
  const { rows } = await action('dns_lookup', { domain: 'www.baidu.com' })
  return `${rows.length} 条记录`
})
const quality = (row) =>
  row.status === 'ok' || row.status === 'unstable'
    ? `${row.ip} 平均 ${row.avg_ms} 毫秒，丢失 ${row.loss_percent}%` +
      (row.status === 'unstable' ? `，不稳定（${row.message}）` : '')
    : ['需确认', `${row.ip} ${row.status}：${row.message}`]
await step('ping 本机', async () =>
  quality((await action('ping', { host: '127.0.0.1', count: 3, interval_ms: 200 })).rows[0]),
)
await step('ping 网关', async () => {
  if (!gateway) return ['跳过', '未识别到网关']
  return quality((await action('ping', { host: gateway, count: 3, interval_ms: 200 })).rows[0])
})
await step('ping 外网 223.5.5.5', async () =>
  quality((await action('ping', { host: '223.5.5.5', count: 3, interval_ms: 200 })).rows[0]),
)
await step('路由追踪 223.5.5.5', async () => {
  const { rows } = await action('traceroute', { host: '223.5.5.5', max_hops: 12 }, 140)
  const known = rows.filter((r) => r.ip).length
  if (!known) return ['需确认', '没有识别到任何一跳']
  return `${rows.length} 跳，其中 ${known} 跳有响应`
})
await step('端口检测', async () => {
  const { rows } = await action('tcp_check', {
    targets: [
      { host: 'www.baidu.com', port: 443 },
      { host: '127.0.0.1', port: 1 },
    ],
    count: 3,
    interval_ms: 200,
  })
  if (rows[1].status !== 'failed' || !rows[1].message.includes('拒绝连接'))
    throw new Error('关闭的端口没有报告为拒绝连接：' + rows[1].message)
  return quality(rows[0])
})
await step('证书检查', async () => {
  const { items } = await action('tls_inspect', { host: 'www.baidu.com', port: 443 })
  return '校验结论：' + items.find((i) => i.label === '校验结论').value
})
await step('探测本机端口', async () => {
  const { nodes } = await action('discover', { networks: ['127.0.0.1'], count: 1 })
  const ports = nodes.find((n) => n.id === '127.0.0.1').ports
  return '开放：' + (ports.map((p) => p.port).join(' ') || '无常用端口')
})
const sample = (port) => ({
  nodes: [
    { id: 'me', label: '本机', kind: 'local' },
    { id: 'self', label: '本机服务', address: '127.0.0.1' },
    { id: 'web', label: '外网', address: 'www.baidu.com' },
    { id: 'gone', label: '不存在的地址', address: '192.0.2.77' },
  ],
  edges: [
    { id: 'up', source: 'me', target: 'web', port: 443 },
    { id: 'refused', source: 'me', target: 'self', port },
    { id: 'silent', source: 'me', target: 'gone', port: 80 },
    { id: 'other', source: 'web', target: 'gone', port: 80 },
  ],
})
await step('按网络图验证', async () => {
  const input = { topology: sample(1), count: 3, interval_ms: 200, timeout_ms: 1500 }
  const { edges } = await action('verify_topology', input, 150)
  const status = Object.fromEntries(edges.map((e) => [e.id, e.status]))
  if (!['ok', 'unstable'].includes(status.up)) throw new Error('外网连线：' + edges[0].message)
  if (status.refused !== 'failed' || !edges[1].message.includes('拒绝'))
    throw new Error('关闭的端口：' + edges[1].message)
  if (status.silent !== 'failed') throw new Error('不存在的地址被判为 ' + status.silent)
  if (status.other !== 'unverified') throw new Error('其他机器之间的连线被判为 ' + status.other)
  return '不通的诊断：' + edges[2].message
})
await step('带宽测试（本机两个进程之间）', async () => {
  let paired
  const code = new Promise((resolve) => (paired = resolve))
  const listening = action('bandwidth_listen', { port: 0, wait_s: 30 }, 60, (text) => {
    const found = text.match(/^配对码 (\S+)，端口 (\d+)/)
    if (found) paired(found)
  })
  const found = await Promise.race([code, listening.then(() => undefined)])
  if (!found) throw new Error('没有取得配对码')
  const input = { host: '127.0.0.1', port: Number(found[2]), code: found[1], seconds: 3 }
  const { rows } = await action('bandwidth_test', { ...input, limit_mbps: 50 })
  await listening
  for (const row of rows)
    if (Math.abs(row.available - 50) > 7.5)
      throw new Error(`限速 50 Mbit/s，${row.direction}测得 ${row.available}`)
  return rows.map((r) => `${r.direction} ${r.available} Mbit/s`).join('，') + '（限速 50）'
})
if (flags.has('--scan'))
  await step('探测本机所在网段', async () => {
    const { nodes, summary } = await action('discover', { count: 2 }, 700)
    const alive = summary.networks.map((n) => `${n.network} 存活 ${n.alive} 台`)
    return alive.join('；') + `；网络图 ${nodes.length} 个节点`
  })
if (!flags.has('--quick'))
  await step('Rust 测试', async () => {
    const show = /^test result|FAILED|panicked|^error/
    const text = await command(
      'cargo',
      ['test', '--workspace', '--locked', '--no-fail-fast'],
      { limit: 3600, show },
    )
    return (text.match(/^test .* \.\.\. ok$/gm)?.length ?? 0) + ' 项通过'
  })
if (!flags.has('--no-ui')) await ui()
if (!flags.has('--no-app')) {
  // Linux 需要图形环境和 WebKitGTK 开发库，缺少时不执行。
  if (process.platform === 'darwin' || process.env.DISPLAY)
    await appInterface({ step, command, running, until, sleep, log, connections, work, target, withDatabase, checkCopy })
  if (process.platform === 'darwin') await app()
}

/** 桌面 App 到指定端口的连接数。界面脚本正常运行后才会建立事件流连接。 */
async function connections(port) {
  const args = ['-nP', '-a', `-iTCP:${port}`, '-sTCP:ESTABLISHED', '-c', 'custos-desktop']
  const text = await command('lsof', args).catch(() => '')
  return text.split('\n').filter((line) => line.startsWith('custos-de')).length
}

// 两端各启动一份独立的临时实例，只核对测试表，不记录凭据或数据。
function checkCopy(port) {
  const client = mysqlClient()
  const result = spawnSync(
    client,
    [
      '--no-defaults',
      '-h127.0.0.1',
      '-P' + port,
      '-uroot',
      '-BN',
      '-e',
      'SELECT id,n FROM custos_copy.orders',
    ],
    { encoding: 'utf8', timeout: 30000 },
  )
  if (result.status !== 0 || result.stdout.trim() !== '1\t0')
    throw new Error('新库中的数据与备份不一致')
}
async function withDatabase(run) {
  const password = 'verify-' + randomUUID()
  secrets.push([password, '<密码>'])
  const example = ['--locked', '-p', 'custos-mysql', '--example', 'serve']
  await command('cargo', ['build', ...example], { limit: 1800 })
  if (finishing) return
  const suffix = process.platform === 'win32' ? '.exe' : ''
  const db = spawn(path.join(target, 'debug/examples/serve' + suffix), {
    stdio: ['pipe', 'pipe', 'ignore'],
    env: { ...process.env, CUSTOS_VERIFY_PASSWORD: password },
  })
  // 关闭标准输入后由它自行停止服务端并删除数据。
  const stop = async () => {
    if (db.exitCode !== null || db.signalCode) return
    const closed = new Promise((resolve) => db.once('close', resolve))
    db.stdin.end()
    await closed
  }
  running.push(stop)
  try {
    const info = await new Promise((resolve, reject) => {
      createInterface({ input: db.stdout }).once('line', (line) => resolve(JSON.parse(line)))
      db.on('error', reject)
      db.on('close', () => reject(new Error('临时 MySQL 启动失败')))
    })
    if (!info) return ['跳过', '本机没有 mysqld']
    return await run(info, password)
  } finally {
    await stop()
    if (running.includes(stop)) running.splice(running.indexOf(stop), 1)
  }
}

/** 启动开发服务，用真实浏览器操作界面。 */
async function ui() {
  let server, browser, page
  const data = path.join(work, 'web-data')
  const stopServer = async () => {
    if (!server?.pid || server.exitCode !== null) return
    const done = new Promise((resolve) => server.on('exit', resolve))
    process.kill(server.pid, 'SIGTERM')
    await Promise.race([done, sleep(25000)])
    // 编译阶段被中断时，编译进程仍在同一进程组中。
    killGroup(server)
  }
  const errors = []
  const shot = (name) =>
    page.screenshot({ path: path.join(folder, name + '.png'), fullPage: true })
  const base = 'http://127.0.0.1:5173/'
  const online = () => page.getByText('● 已连接').waitFor({ timeout: 20000 })
  const result = () => page.locator('main .task-state')
  const taskId = () => result().getAttribute('data-task')
  const sameTab = async (url) => {
    await result().waitFor()
    if (page.url() !== url || !url.includes('#/action/')) throw new Error('执行后离开动作标签')
  }
  const state = (text, seconds = 30) =>
    result().getByText(text).waitFor({ timeout: seconds * 1000 })
  const open = async (title) => {
    await page.goto(base + '#/')
    await page.getByRole('button', { name: '查找', exact: true }).click()
    await page.getByRole('option').filter({ has: page.getByText(title, { exact: true }) }).click()
    await page.locator('form').first().waitFor()
  }
  const fill = async (field, value) => {
    const input = page.locator(`[data-path="${field}"] input`)
    if (!(await input.isVisible())) await page.getByText('高级选项').click()
    await input.fill(String(value))
  }
  const run = async () => {
    const url = page.url()
    await page.getByRole('button', { name: '执行动作' }).click()
    const confirm = page.locator('dialog[open]').getByRole('button', { name: '确认执行' })
    if (await confirm.isVisible()) await confirm.click()
    await sameTab(url)
  }
  /** 启动临时 MySQL，在界面上新增连接、测试、终止会话、查看审计，最后删除连接。 */
  async function connectionUi() {
    return withDatabase(async (info, password) => {
      const name = '验证用数据库'
      await page.goto(base + '#/connections/new')
      await page.getByLabel('类型').selectOption({ label: 'MySQL' })
      await page.getByLabel('名称', { exact: true }).fill(name)
      await page.getByLabel('环境', { exact: true }).selectOption('production')
      await fill('/config/host', '127.0.0.1')
      await fill('/config/port', info.port)
      await fill('/config/user', 'ops')
      await shot('9-新连接表单')
      await page.getByLabel('密码').fill('wrong-' + password)
      await page.getByRole('button', { name: '测试连接' }).click()
      await page.getByText('用户名或密码错误').waitFor()
      await page.getByLabel('密码').fill(password)
      await page.getByRole('button', { name: '测试连接' }).click()
      await page.getByText('连接成功').first().waitFor()
      await shot('9-新增连接')
      await page.getByRole('button', { name: '保存', exact: true }).click()
      await page.waitForURL(/#\/connections\/\d+$/)
      await page.getByRole('button', { name: '测试连接' }).click()
      await page.getByText(/上次测试.*成功/).waitFor()
      await page
        .locator('.production')
        .getByText('ops@127.0.0.1:' + info.port)
        .waitFor()
      if (
        !(await page
          .locator('.production')
          .evaluate((el) => getComputedStyle(el).backgroundColor === 'rgb(179, 38, 30)'))
      )
        throw new Error('生产环境横条未显示为红色')
      await shot('9-连接详情')
      if (
        await page.evaluate(
          (p) =>
            [location.href, JSON.stringify(localStorage), JSON.stringify(sessionStorage)].some((x) =>
              x.includes(p),
            ) || !!document.querySelector('input[type=password]'),
          password,
        )
      )
        throw new Error('密码未清除')
      const detail = page.url()
      await page.goto(base + '#/')
      await page.locator('main tbody tr', { hasText: name }).last().waitFor()
      await shot('9-总览深色')
      await page.getByLabel('主题').selectOption('light')
      await shot('9-总览浅色')
      await page.goto(detail)
      await page.getByRole('link', { name: '编辑', exact: true }).click()
      const collect = page.getByRole('checkbox', { name: /指标采集/ })
      await collect.uncheck()
      await page.getByLabel('环境', { exact: true }).selectOption('test')
      await page.getByRole('button', { name: '保存', exact: true }).click()
      await page.waitForURL(detail)
      await page.locator('.production').waitFor({ state: 'hidden' })
      await page.getByRole('link', { name: '编辑', exact: true }).click()
      await collect.waitFor()
      if (await collect.isChecked()) throw new Error('关闭指标采集后没有保存')
      await collect.check()
      await page.getByLabel('环境', { exact: true }).selectOption('production')
      await page.getByRole('button', { name: '保存', exact: true }).click()
      await page.waitForURL(detail)
      await page.locator('.production').waitFor()
      await page.getByLabel('主题').selectOption('dark')
      const home = page.url()
      await page.locator('.action-link', { hasText: '实例概况' }).click()
      await run()
      await state('成功')
      await page.getByText('缓冲池命中率').waitFor()
      await shot('9-实例概况')
      await page.goto(home)
      await page.getByRole('treeitem', { name: '概况', exact: true }).click()
      await page.locator('.instance').getByText('缓冲池命中率').waitFor()
      await page.locator('.instance').getByText('统计中', { exact: true }).waitFor()
      await page.locator('.instance').getByText('大小统计时间').waitFor({ timeout: 45000 })
      await shot('9-实时概况')
      const { DatabaseSync } = await import('node:sqlite')
      const store = new DatabaseSync(path.join(data, 'tasks.db'), { readOnly: true })
      try {
        const counts = () => JSON.stringify(store.prepare(
          'SELECT (SELECT count(*) FROM tasks) t,(SELECT count(*) FROM events) e,(SELECT count(*) FROM audit) a',
        ).get())
        const before = counts()
        const overview = page.url()
        const theme = page.getByLabel('主题')
        const ranges = page.locator('.ranges')
        const curve = page.locator('.plots svg').first()
        await ranges.getByText('1 小时', { exact: true }).click({ timeout: 60000 })
        await page.locator('.strip > div').nth(1).locator('strong:not(:has-text("不可用"))').waitFor({ timeout: 105000 })
        await curve.focus()
        await page.keyboard.press('Home')
        await page.locator('.plots .reading').first().waitFor()
        await page.keyboard.press('ArrowRight')
        if (Number(await curve.getAttribute('aria-valuenow')) !== 1) throw new Error('指标键盘导航失败')
        await curve.hover()
        await shot('26-概况深色')
        await ranges.getByText('7 天', { exact: true }).click()
        await curve.waitFor()
        await theme.selectOption('light')
        await shot('26-概况浅色')
        await page.setViewportSize({width:375,height:812})
        await shot('26-概况窄屏')
        await page.goto(base + '#/')
        await page.locator('.trend svg').first().waitFor()
        await shot('26-总览窄屏')
        await page.setViewportSize({width:1440,height:900})
        await shot('26-总览浅色')
        await theme.selectOption('dark')
        await shot('26-总览深色')
        if (counts() !== before) throw new Error('采集或查询指标产生了任务、事件或审计')
        await page.goto(overview)
        await page.locator('.instance').getByText('缓冲池命中率').waitFor()
        const connections = page.locator('.metrics strong').first()
        const baseline = await connections.innerText()
        if (flags.has('--soak')) {
          const minutes = (stamp) => (stamp === '刚刚' ? 0 : Number.parseInt(stamp))
          let previous = 0
          const start = Date.now()
          let renewed = false
          do {
            const response = await page.waitForResponse(/\/api\/views\/[^/]+\/overview$/, { timeout: 45000 })
            if (!response.ok() || before !== counts()) throw new Error('连续刷新时请求失败或持久化记录变化')
            const { output } = await response.json()
            if (output.metrics[0].value !== Number(baseline)) throw new Error('连续刷新时连接数变化')
            const stamp = output.items.find((i) => i.label === '大小统计时间')?.value
            // 首次显示统计时间已过去一个刷新周期，留出界面调度时间。
            if (!stamp) continue
            const reset = minutes(stamp) < previous
            if (reset && Date.now() - start < 580000) throw new Error('大小统计缓存提前失效')
            renewed ||= reset
            previous = minutes(stamp)
          } while (Date.now() - start < 600000 || (!renewed && Date.now() - start < 650000))
          if (!renewed) throw new Error('大小统计缓存到期后没有更新')
        }
        await page.getByRole('treeitem', { name: '会话', exact: true }).click()
        const live = page.locator('.live-grid')
        await live.getByText('阻塞中', { exact: true }).waitFor()
        const holder = live.locator('tbody tr', { hasText: 'batch' })
        await live.locator('tbody tr', {hasText:'UPDATE orders'}).click()
        await page.locator('.row-details').getByText(/UPDATE orders/).waitFor()
        if (!/^(?:\d+:)?\d{2}:\d{2}$/.test(await live.locator('tbody tr[aria-selected="true"] td[data-label="时长"]').innerText()))
          throw new Error('会话时长格式不符')
        await shot('9-实时会话')
        await page.getByLabel('刷新间隔').selectOption('2')
        await holder.click({button:'right'})
        await page.waitForResponse(/\/api\/views\/[^/]+\/sessions$/)
        await page.getByRole('menuitem', { name: '终止会话' }).waitFor()
        await shot('9-会话菜单')
        await page.keyboard.press('Escape')
        await page.getByLabel('刷新间隔').selectOption('0')
        await page.getByLabel('筛选', {exact:true}).fill('batch')
        if (await live.locator('tbody tr').count() !== 1 ||
            await holder.getAttribute('aria-selected') !== 'true' || before !== counts())
          throw new Error('刷新后筛选、选中行或持久化记录异常')
        await page.getByRole('treeitem', {name:'锁等待',exact:true}).click()
        await page.locator('.live-grid').getByText('shop.orders').waitFor()
        await shot('9-实时锁等待')
      } finally {
        store.close()
      }
      await page.goto(home)
      // 仅锁定临时实例中的测试账号，模拟预览后无法登录。
      const restrict = (enabled) => {
        const client = mysqlClient()
        const result = spawnSync(client, ['--no-defaults', '-h127.0.0.1', '-P' + info.port, '-uroot'], {
          input: enabled ? "ALTER USER ops@'%' ACCOUNT LOCK" : "ALTER USER ops@'%' ACCOUNT UNLOCK",
          timeout: 30000,
        })
        if (result.status !== 0) throw new Error('未能切换临时账号锁定状态')
      }
      const dialog = page.locator('dialog[open]')
      const previewPassword = async () => {
        await page.goto(home)
        await page.locator('.action-link', { hasText: '修改密码' }).click()
        await page.getByRole('button', { name: '预览影响' }).click()
        await dialog.getByText('密码策略', { exact: true }).waitFor()
        await dialog.locator('.command code', { hasText: "BY '<新密码>'" }).waitFor()
      }
      const generatePassword = async () => {
        await dialog.getByRole('button', { name: '随机生成 24 位' }).click()
        const generated = await dialog.locator('.generated').innerText()
        secrets.push([generated, '<密码>'])
        await dialog.getByRole('button', { name: '隐藏', exact: true }).click()
        if (generated.length !== 24 || await dialog.locator('.generated').count())
          throw new Error('一次性密码显示异常')
        await dialog.getByLabel('确认名称').fill(name)
        return generated
      }
      const mobileShot = async (label) => {
        await page.setViewportSize({ width: 375, height: 800 })
        await shot(label)
        if (await page.evaluate(() => [document.documentElement, ...document.querySelectorAll('dialog[open]')]
          .some(el => el.scrollWidth > el.clientWidth + 1))) throw new Error('手机改密界面溢出')
        await page.setViewportSize({ width: 1440, height: 900 })
      }
      const tested = [password]
      await previewPassword()
      await shot('11-改密深色')
      await mobileShot('11-改密手机')
      await page.setViewportSize({ width: 375, height: 800 })
      await dialog.getByLabel('确认名称').scrollIntoViewIfNeeded()
      await shot('11-改密手机确认')
      await page.setViewportSize({ width: 1440, height: 900 })
      tested.push(await generatePassword())
      const client = mysqlClient()
      if (spawnSync(client, ['--version']).status === 0) {
        restrict(true)
        try {
          await dialog.locator('form .danger').click()
          await state('失败')
        } finally {
          restrict(false)
        }
        await page.goto(home)
        await page.locator('main h2', { hasText: '密码待确认' }).waitFor()
        await page.locator('main .rotation-error').waitFor()
        await shot('11-待确认深色')
        await mobileShot('11-待确认手机')
        await page.getByLabel('主题').selectOption('light')
        await shot('11-待确认浅色')
        await page.getByRole('button', { name: '测试新密码' }).click()
        await page.locator('main .buttons', { hasText: '测试新密码' }).locator('[data-state=failed]').waitFor()
        await page.getByRole('button', { name: '测试原密码' }).click()
        await page.getByRole('button', { name: '选用原密码' }).click()
        await page.getByRole('button', { name: '测试连接' }).waitFor()
        await previewPassword()
        await shot('11-改密浅色')
        tested.push(await generatePassword())
      }
      await dialog.locator('form .danger').click()
      await state('成功')
      await page.getByText('新密码已重新登录验证', { exact: true }).waitFor()
      await shot('11-改密成功')
      await page.getByLabel('主题').selectOption('dark')
      if (await page.evaluate((values) => values.some(v => [
        location.href, JSON.stringify(localStorage), JSON.stringify(sessionStorage),
        document.body.innerText, ...Array.from(document.querySelectorAll('input'), el => el.value),
      ].some(text => text.includes(v))), tested)) throw new Error('改密后页面残留密码')
      await page.goto(home)
      let backup
      await page.locator('.action-link', { hasText: '检查备份工具' }).click()
      await run()
      if (await until(async () => (await page.getByText('将使用', { exact: true }).count()) ? 'yes'
        : (await page.getByText('没有找到 mysqldump').count()) && 'no', 30, '检查备份工具') === 'yes') {
        await page.goto(home)
        await page.locator('.action-link', { hasText: /^备份/ }).click()
        await run()
        await state('成功')
        await page.getByText('备份大小', { exact: true }).waitFor()
        await page.getByText('1 张表，1 行', { exact: true }).waitFor()
        await shot('9-备份结果')
        backup = await taskId()
        await page.getByRole('treeitem', { name: '备份与计划' }).click()
        await page.waitForURL(/#\/backups\/\d+$/)
        const backups = page.url()
        const button = (name) => page.getByRole('button', { name, exact: true })
        await button('＋ 新增计划…').click()
        await page.getByLabel('计划名称').fill('每日副本')
        await page
          .locator('dialog[open]')
          .getByText(/接下来/)
          .waitFor()
        await shot('10-计划')
        await page.setViewportSize({ width: 375, height: 800 })
        await shot('10-手机计划')
        await page.setViewportSize({ width: 1440, height: 900 })
        await button('保存计划').click()
        await button('停用').click()
        await button('启用').click()
        await button('停用').waitFor()
        await button('立即执行').click()
        const planned = page.locator('tbody tr').filter({ hasText: '计划 · 每日副本' })
        await planned.waitFor({ timeout: 90000 })
        const plannedId = await planned.getAttribute('data-row')
        await button('历史').click()
        await page
          .locator('dialog[open]')
          .getByText('任务 #' + plannedId)
          .waitFor()
        await button('关闭').click()
        const downloaded = page.waitForEvent('download')
        await planned.getByText('下载').click()
        const file = await downloaded
        if ((await file.failure()) || new URL(file.url()).search)
          throw new Error('浏览器下载失败或带有查询参数')
        await page.getByLabel('关闭下载提示').click()
        await planned.getByText('更多').click()
        await page.getByRole('dialog', { name: '备份详情' }).getByText('校验文件').waitFor()
        await shot('10-备份详情')
        await button('锁定').click()
        await button('解除锁定').waitFor()
        if (await button('删除').isEnabled()) throw new Error('已锁定备份仍可删除')
        await button('解除锁定').click()
        await button('删除').click()
        await page.getByLabel('确认连接名称').fill('错误名称')
        if (await button('确认删除').isEnabled()) throw new Error('未核对删除确认名称')
        await shot('10-删除确认')
        await page.locator('dialog[open]').getByRole('button', { name: '取消' }).click()
        await button('恢复验证').click()
        const picker = page.locator('[data-path="/backup_id"] select')
        if ((await picker.inputValue()) !== plannedId) throw new Error('验证编号未填好')
        await run()
        await state('成功', 90)
        await page.getByText('可以恢复', { exact: true }).waitFor()
        await page.goto(backups)
        await planned.getByText('已恢复验证').waitFor()
        await shot('10-备份深色')
        await page.getByLabel('主题').selectOption('light')
        await shot('10-备份浅色')
        await page.setViewportSize({ width: 375, height: 800 })
        await shot('10-备份手机')
        if (await page.locator('main').evaluate((e) => e.scrollWidth > e.clientWidth))
          throw new Error('备份页面溢出')
        await page.setViewportSize({ width: 1440, height: 900 })
        await page.getByLabel('主题').selectOption('dark')
        await planned.getByText('恢复…', { exact: true }).click()
        if ((await picker.inputValue()) !== plannedId) throw new Error('恢复编号未填好')
        await fill('/database', 'custos_copy')
        await button('预览影响').click()
        await page.getByLabel('确认名称').fill(name)
        await shot('10-恢复新库')
        await page.setViewportSize({ width: 375, height: 800 })
        await shot('10-手机恢复确认')
        await page.setViewportSize({ width: 1440, height: 900 })
        await page.locator('dialog[open] form .danger').click()
        await state('成功', 90)
        checkCopy(info.port)
        await page.goto(home)
        await page.locator('.action-link', { hasText: '恢复验证' }).click()
        await button('修改参数').click()
        await page.locator('[data-path="/backup_id"] select').selectOption(backup)
        await run()
        await state('成功', 60)
        await page.getByText('可以恢复', { exact: true }).waitFor()
        await shot('9-恢复验证')

      } else say('本机没有 mysqldump，未验证备份')
      await page.goto(home)
      await page.locator('.action-link', { hasText: '当前会话' }).click()
      await run()
      await state('成功')
      const row = page.locator('tbody tr', { hasText: 'batch' })
      if (!(await row.innerText()).includes(String(info.session))) throw new Error('会话编号不符')
      await shot('9-当前会话')
      await shot('9-同一标签执行结果')
      const actionUrl = page.url()
      const previous = await taskId()
      await page.getByRole('button', {name:'重新执行'}).click()
      await until(async () => (await taskId()) !== previous, 20, '创建新任务')
      await sameTab(actionUrl)
      await state('成功')
      await page.getByRole('button', {name:'修改参数'}).waitFor()
      await shot('9-表单收起')
      const latest = await taskId()
      await page.reload()
      await state('成功')
      if (latest !== await taskId()) throw new Error('恢复时自动重新执行了动作')
      // 从结果行进入，参数与连接已填好。
      await row.getByRole('button', { name: '终止会话' }).click()
      await page.getByRole('button', { name: '预览影响' }).waitFor()
      await page.getByRole('tab', { name: /当前会话/ }).click()
      await row.waitFor()
      if (latest !== await taskId()) throw new Error('切换标签后结果丢失')
      await shot('9-切换标签后保留结果')
      await page.getByRole('tab', { name: /终止会话/ }).click()
      await page.getByRole('button', { name: '预览影响' }).click()
      const confirm = page.getByLabel('确认名称')
      await confirm.waitFor()
      await page.locator('dialog[open] .command').getByText('KILL CONNECTION ' + info.session + ';').waitFor()
      const execute = page.locator('dialog[open] form .danger')
      await confirm.fill('验证用')
      if (await execute.isEnabled()) throw new Error('名称不一致时仍可执行')
      await confirm.fill(name)
      await shot('9-确认终止会话')
      await page.setViewportSize({ width: 375, height: 800 })
      await page.emulateMedia({ colorScheme: 'dark' })
      await shot('9-手机确认终止会话')
      const width = await page.evaluate(() => document.documentElement.scrollWidth)
      await page.setViewportSize({ width: 1440, height: 900 })
      await page.emulateMedia({ colorScheme: 'light' })
      if (width > 375) throw new Error(`手机宽度下页面宽 ${width}，超出屏幕`)
      const url = page.url()
      await execute.click()
      await sameTab(url)
      await state('成功')
      await page.getByText('已终止', { exact: true }).first().waitFor()
      await page.goto(base + '#/audit')
      await page.getByLabel('动作标识').fill('kill_session')
      await page.getByLabel('动作标识').press('Enter')
      // 一条创建，一条结束。
      await until(async () => (await page.locator('tbody tr').count()) === 2, 10, '筛选审计')
      await page.locator('tbody tr', { hasText: '创建任务' }).waitFor()
      await shot('9-审计')
      // 占用表的会话已终止，此时才能覆盖。
      if (backup) {
        // 覆盖原库：预览指出先备份，确认后先完成备份再恢复。
        await page.goto(home)
        await page.locator('.action-link', { hasText: /^恢复(?!验证)/ }).click()
        await page.getByRole('button',{name:'修改参数'}).click()
        await page.locator('[data-path="/backup_id"] select').selectOption(backup)
        await fill('/database','')
        await page.getByRole('button', { name: '预览影响' }).click()
        await page.getByLabel('确认名称').waitFor()
        await page.locator('dialog[open]').getByText(/执行前先备份 shop/).waitFor()
        await page.getByLabel('确认名称').fill(name)
        await shot('9-确认恢复')
        await page.locator('dialog[open] form .danger').click()
        await state('成功', 60)
        await page.getByText('目标', { exact: true }).waitFor()
        await shot('9-恢复结果')
        await page.getByRole('link',{name:/查看执行前自动备份/}).click()
        await page.getByRole('dialog',{name:'备份详情'}).getByText(/执行前自动/).waitFor()
        await page.keyboard.press('Escape')
      }
      await page.goto(home)
      for (const label of ['删除', '确认删除'])
        await page.getByRole('button', { name: label, exact: true }).click()
      await page.waitForURL(/#\/connections$/)
      for (const file of ['tasks.db', 'tasks.db-wal', 'tasks.db.metrics', 'tasks.db.metrics-wal'])
        if (existsSync(path.join(data, file)) && tested.some(value => readFileSync(path.join(data, file)).includes(value)))
          throw new Error('数据库中存在明文密码')
      return 'MySQL ' + info.version
    })
  }
  try {
    await step('界面：启动服务与浏览器', async () => {
      server = spawn('bash', ['scripts/dev.sh'], {
        detached: true,
        stdio: ['ignore', 'pipe', 'pipe'],
        env: { ...process.env, CUSTOS_DEV_DIR: data },
      })
      running.push(stopServer)
      let exited = false
      server.on('exit', () => (exited = true))
      for (const stream of [server.stdout, server.stderr])
        createInterface({ input: stream }).on('line', (line) => log('  dev: ' + line))
      await until(
        async () => {
          if (exited)
            throw new Error('开发服务启动失败。如果另一个终端正在运行 dev.sh，请先停止它')
          return fetch(base).then((r) => r.ok, () => false)
        },
        1800,
        '启动开发服务',
      )
      // WebKit 与 macOS 桌面 App 使用的内核相同。
      const kind = process.env.CUSTOS_BROWSER ?? 'webkit'
      const executablePath = process.env.CUSTOS_BROWSER_PATH
      const browsers = path.join(work, 'browsers')
      const require = createRequire(path.join(root, 'web/package.json'))
      if (!executablePath)
        await command(
          process.execPath,
          [path.join(path.dirname(require.resolve('playwright')), 'cli.js'), 'install', kind],
          { limit: 900, env: { PLAYWRIGHT_BROWSERS_PATH: browsers } },
        )
      process.env.PLAYWRIGHT_BROWSERS_PATH ??= browsers
      browser = await require('playwright')[kind].launch({
        executablePath,
        // Playwright 默认会在 Ctrl-C 时直接退出进程，使服务来不及停止。
        handleSIGINT: false,
        handleSIGTERM: false,
        handleSIGHUP: false,
      })
      page = await browser.newPage({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 1, locale: 'zh-CN' })
      page.setDefaultTimeout(15000)
      page.on('pageerror', (e) => errors.push(String(e)))
      page.on('console', (m) => m.type() === 'error' && errors.push(m.text()))
      return kind + ' ' + browser.version()
    })
    if (!page) return
    await step('界面：首页', async () => {
      await page.goto(base)
      await online()
      await page.getByRole('treeitem', { name: /网络诊断/ }).waitFor()
      await page.getByRole('button', { name: '查找', exact: true }).click()
      const count = await page.getByRole('option').count()
      await page.keyboard.press('Escape')
      await shot('1-首页')
      if (count < 17) throw new Error(`只显示了 ${count} 个动作`)
      return count + ' 个动作'
    })
    await step('界面：表单校验与端口检测', async () => {
      await open('端口检测')
      await fill('/targets/0/host', '127.0.0.1')
      await fill('/targets/0/port', 99999)
      await page.getByRole('button', { name: '执行动作' }).click()
      await page.getByText('最大值 65535').waitFor()
      await fill('/targets/0/port', 5173)
      await page.getByRole('button', { name: '添加一行' }).click()
      await fill('/targets/1/host', '127.0.0.1')
      await fill('/targets/1/port', 1)
      await fill('/count', 2)
      await run()
      await state('成功')
      const text = await page.locator('table').innerText()
      await shot('2-端口检测')
      await shot('2-参数摘要与结果')
      if (!text.includes('正常') || !text.includes('拒绝连接'))
        throw new Error('结果表格不正确：' + text)
    })
    await step('界面：500 行表格键盘选取', async () => {
      // 仅在独立测试页扩充端口检测的响应，不写入服务。
      const test = await browser.newPage({ viewport: { width: 1440, height: 900 } })
      try {
        await test.route(/\/api\/tasks\/\d+$/, async (route) => {
          const response = await route.fetch()
          const json = await response.json()
          const rows = json.result?.rows
          if (rows?.length) json.result.rows = Array.from({ length: 500 }, (_, i) => rows[i % rows.length])
          await route.fulfill({ response, json })
        })
        await test.goto(base + '#/tasks/' + await taskId())
        await test.locator('tbody tr').nth(499).waitFor()
        const ms = await test.evaluate(async () => {
          const row = document.querySelector('tbody tr')
          row.click()
          const times = []
          for (let i = 0; i < 40; i++) {
            const start = performance.now()
            document.activeElement.dispatchEvent(
              new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true }),
            )
            await new Promise(requestAnimationFrame)
            times.push(performance.now() - start)
          }
          if (document.activeElement !== document.querySelectorAll('tbody tr')[40])
            throw new Error('选中行不正确')
          return times.sort((a, b) => a - b)[36]
        })
        if (ms > 200) throw new Error('表格移动过慢')
        return '移动选中行 90% 的帧不超过 ' + Math.ceil(ms) + ' 毫秒'
      } finally {
        await test.close()
      }
    })
    // 本机网络页面含 MAC 地址，不截图。
    for (const [title, input] of [
      ['本机网络', {}],
      ['连通性检测', { '/host': gateway ?? '127.0.0.1', '/count': 2 }],
      ['路由追踪', { '/host': gateway ?? '127.0.0.1' }],
    ])
      await step('界面：' + title, async () => {
        await open(title)
        for (const [field, value] of Object.entries(input)) await fill(field, value)
        await run()
        await state(/成功|失败/, 60)
        if (title !== '本机网络') await shot('3-' + title)
        await state('成功', 1)
        if (await page.locator('.panel').nth(1).locator('pre').count())
          throw new Error('结果没有显示为表格')
      })
    await step('界面：实时日志、断线恢复与取消', async () => {
      await open('网卡流量')
      await fill('/seconds', 60)
      await run()
      const line = (n) => page.locator('.logs').getByText(`第 ${n} 次`).first()
      await line(2).waitFor()
      await page.context().setOffline(true)
      try {
        const id = await taskId()
        await until(async () => {
          const response = await fetch(base + 'api/tasks/' + id + '/events?after=0&limit=100')
          return response.ok && (await response.text()).includes('第 4 次')
        }, 20, '生成离线期间的日志')
      } finally {
        await page.context().setOffline(false)
      }
      // 离线模式不会断开已建立的连接，刷新页面以重新订阅并补齐历史。
      await page.reload()
      await online()
      await line(3).waitFor()
      await line(4).waitFor()
      await page.getByRole('button', { name: '取消任务' }).click()
      await state('已取消')
      await shot('4-取消任务')
    })
    await step('界面：谨慎操作的确认', async () => {
      await open('探测网段与端口')
      await page.getByRole('button', { name: '添加一行' }).click()
      await fill('/networks/0', '127.0.0.1')
      await fill('/ports', '22,5173')
      await fill('/count', 1)
      const dialog = page.locator('dialog[open]')
      await page.getByRole('button', { name: '执行动作' }).click()
      await dialog.waitFor()
      await shot('5-确认')
      await dialog.getByRole('button', { name: '取消' }).click()
      const url = page.url()
      if (url.includes('/tasks/') || await result().count()) throw new Error('取消后仍然执行了')
      await page.getByRole('button', { name: '执行动作' }).click()
      await dialog.getByRole('button', { name: '确认执行' }).click()
      await sameTab(url)
      await state('成功', 60)
    })
    await step('界面：从探测结果创建网络图', async () => {
      const node = page.locator('[data-node="127.0.0.1"]')
      await node.click()
      await page.getByText('链路：本机 → 127.0.0.1').waitFor()
      await page.locator('.edges button', { hasText: '127.0.0.1:5173' }).click()
      await page.locator('.edges pre').waitFor()
      await shot('6-探测结果')
      await node.click({ modifiers: ['Shift'] })
      await page.getByRole('button', { name: '用所选 1 个节点创建网络图' }).click()
      await page.getByLabel('新节点地址').waitFor()
      // 增加一个必然不通的端口。
      await page.getByLabel('新节点名称').fill('未开放的服务')
      await page.getByLabel('新节点地址').fill('127.0.0.1')
      await page.getByLabel('新节点端口').fill('1')
      await page.getByRole('button', { name: '添加目标' }).click()
      const count = await page.locator('[data-node]').count()
      if (count !== 3) throw new Error(`应有 3 个节点，实际 ${count} 个`)
    })
    await step('界面：保存网络图并验证', async () => {
      const nodes = page.locator('[data-node]')
      // 拖动节点，位置应随配置保存。
      const box = await nodes.last().boundingBox()
      await page.mouse.move(box.x + 20, box.y + 20)
      await page.mouse.down()
      await page.mouse.move(box.x + 60, box.y + 70, { steps: 5 })
      await page.mouse.up()
      await page.getByLabel('配置名称').fill('验证用网络图')
      await page.getByRole('button', { name: '保存', exact: true }).click()
      await page.getByText('已保存「验证用网络图」').waitFor()
      const place = await nodes.last().getAttribute('transform')
      // 导出后重新导入，得到自动编号的副本。
      const list = page.locator('.presets li')
      await list.first().getByRole('button', { name: '导出' }).click()
      const text = await page.getByLabel('配置内容', { exact: true }).inputValue()
      await page.locator('dialog[open]').getByRole('button', { name: '关闭' }).click()
      await page.getByRole('button', { name: '导入', exact: true }).click()
      await page.getByLabel('粘贴配置内容').fill(text)
      await page.getByRole('button', { name: '确认导入' }).click()
      await page.getByText('已导入「验证用网络图 (2)」').waitFor()
      await page.reload()
      await list.nth(1).waitFor()
      if ((await nodes.count()) !== 1) throw new Error('刷新后仍保留旧内容')
      await list.nth(1).getByRole('button', { name: '载入' }).click()
      await page.getByText('已载入「验证用网络图 (2)」').waitFor()
      if ((await nodes.last().getAttribute('transform')) !== place)
        throw new Error('节点位置没有保存')
      await page.getByRole('treeitem', { name: '验证用网络图 (2)' }).click()
      await page.waitForURL(/preset=\d+$/)
      await page.reload()
      await page.getByText('已载入「验证用网络图 (2)」').waitFor()
      if ((await nodes.last().getAttribute('transform')) !== place)
        throw new Error('网络图标签没有恢复节点位置')
      await shot('6-编辑网络图')
      await run()
      await state('成功', 40)
      await nodes.filter({ hasText: '未开放的服务' }).click()
      await page.getByText('主机可达但端口被拒绝').first().waitFor()
      await shot('6-验证结果')
      await open('按网络图验证')
      for (const label of ['删除', '确认删除'])
        await list.first().getByRole('button', { name: label }).click()
      await page.getByText('已删除').waitFor()
    })
    await step('界面：带宽测试', async () => {
      await open('带宽测试：在对端等待')
      await run()
      const text = await page.getByText(/^\s*配对码 \S+，端口/).first().innerText()
      const [, code] = text.match(/配对码 (\S+)，/)
      await open('带宽测试')
      await fill('/host', '127.0.0.1')
      await fill('/code', code)
      await fill('/seconds', 3)
      await fill('/limit_mbps', 50)
      await run()
      await state('成功', 40)
      await page.getByText('已用只包含两端机器自身的流量').waitFor()
      await shot('6-带宽测试')
    })
    await step('界面：连接与危险操作', connectionUi)
    await step('界面：1000 个节点的网络图', async () => {
      await open('按网络图验证')
      const big = { nodes: [{ id: 'local', kind: 'local' }], edges: [] }
      for (let i = 0; i < 999; i++) {
        big.nodes.push({ id: 'n' + i, address: `10.0.${i >> 8}.${i & 255}` })
        big.edges.push({ id: 'e' + i, source: 'local', target: 'n' + i, port: 80 })
      }
      const content = {
        name: '大图',
        plugin: 'custos.netdiag',
        action: 'verify_topology',
        input: { topology: big },
      }
      await page.getByRole('button', { name: '导入', exact: true }).click()
      await page.getByLabel('粘贴配置内容').fill(JSON.stringify(content))
      await page.getByRole('button', { name: '确认导入' }).click()
      await page.getByText('已导入「大图」').waitFor()
      const item = page.locator('.presets li', { hasText: '大图' })
      await item.getByRole('button', { name: '载入' }).click()
      await page.locator('[data-node="n998"]').waitFor({ state: 'attached' })
      // 在页面内连续平移，统计最慢的一帧。
      const slowest = await page.evaluate(async () => {
        const svg = document.querySelector('.canvas')
        svg.setPointerCapture = () => {}
        const fire = (type, x) =>
          svg.dispatchEvent(new PointerEvent(type, { bubbles: true, clientX: x, clientY: 300 }))
        const frame = () => new Promise((resolve) => requestAnimationFrame(resolve))
        fire('pointerdown', 300)
        await frame()
        let last = await frame()
        const times = []
        for (let i = 1; i <= 40; i++) {
          fire('pointermove', 300 + i * 5)
          const now = await frame()
          times.push(now - last)
          last = now
        }
        fire('pointerup', 500)
        return times.sort((a, b) => a - b)[Math.floor(times.length * 0.9)]
      })
      await page.getByLabel('查找节点').fill('10.0.3.')
      await page.getByText('找到 231 个').waitFor()
      if (slowest > 200) throw new Error(`平移时每帧 ${slowest.toFixed(0)} 毫秒，过慢`)
      return `平移时 90% 的帧不超过 ${slowest.toFixed(0)} 毫秒`
    })
    await step('界面：任务记录与手机宽度', async () => {
      await page.goto(base + '#/tasks')
      await page.locator('table a').first().waitFor()
      await shot('7-任务记录')
      await page.setViewportSize({ width: 375, height: 800 })
      await page.emulateMedia({ colorScheme: 'dark' })
      await shot('8-手机深色')
      const width = await page.evaluate(() => document.documentElement.scrollWidth)
      if (width > 375) throw new Error(`页面宽度 ${width}，超出屏幕`)
    })
    await step('界面：浏览器报错', async () => {
      // 主动断网与刷新会产生预期内的网络错误。
      const real = errors.filter((e) => !/network|offline|Failed to load|cancelled|aborted/i.test(e))
      errors.forEach((e) => log('  ' + e))
      if (real.length) throw new Error(real.join('；'))
      return '无'
    })
  } finally {
    await browser?.close().catch(() => {})
    if (server?.pid)
      await step('界面：停止服务', async () => {
        await stopServer()
        if (existsSync(path.join(data, 'runtime.json'))) throw new Error('服务没有正常退出')
      })
  }
}

/** 正式版不含测试接口，通过进程、连接和接口判断是否正常。 */
async function app() {
  await step('桌面 App：构建', () =>
    command('./scripts/build-app.sh', [], { limit: 3600, show: /^error|已生成/ }).then(() => ''),
  )
  if (results.at(-1).status === '失败') return
  const bundle = path.join(target, 'release/bundle/macos/Custos.app')
  const data = path.join(work, 'app-data')
  mkdirSync(data, { recursive: true, mode: 0o700 })
  const launch = () => command('open', ['--env', 'CUSTOS_DATA_DIR=' + data, '--env', 'CUSTOS_KEY_STORE=file', bundle])
  const read = (name) => {
    try {
      return readFileSync(path.join(data, name), 'utf8')
    } catch {
      return undefined
    }
  }
  const runtime = () => {
    const text = read('runtime.json')
    return text && JSON.parse(text)
  }
  const api = async (name, body) => {
    const reply = await fetch(`http://127.0.0.1:${runtime().port}/api/${name}`, {
      method: body === undefined ? 'GET' : 'POST',
      headers: { authorization: 'Bearer ' + read('token'), 'content-type': 'application/json' },
      body: body && JSON.stringify(body),
    })
    const text = await reply.text()
    if (!reply.ok) throw new Error(`${name} 返回 ${reply.status}：${text}`)
    return text && JSON.parse(text)
  }
  const list = (program, args) => command(program, args).catch(() => '')
  const pid = async () => (await list('pgrep', ['-x', 'custos-desktop'])).trim()
  const connected = async () => runtime() && (await connections(runtime().port)) > 0
  const quit = async () => {
    const id = await pid()
    if (id) process.kill(Number(id), 'SIGTERM')
    await until(async () => !(await pid()), 15, '退出 App')
  }
  if (await pid()) {
    results.push({ name: '桌面 App：运行', status: '跳过', note: 'Custos 正在运行，请退出后重试' })
    return
  }
  let service, task
  running.push(async () => {
    await quit()
    if (runtime()) await api('shutdown', null)
    await until(() => !runtime(), 25, '停止服务')
  })
  await step('桌面 App：启动并连接服务', async () => {
    await command('codesign', ['--verify', '--deep', bundle])
    await launch()
    await until(runtime, 60, '启动服务')
    await until(connected, 60, '建立界面到服务的连接')
    service = runtime().pid
    const { plugins, errors } = await api('plugins')
    if (errors.length) throw new Error(JSON.stringify(errors))
    return `插件 ${plugins.map((p) => p.id + ' ' + p.version).join('、')}`
  })
  await step('桌面 App：经服务访问内网', async () => {
    if (!gateway) return ['跳过', '未识别到网关']
    // 首次访问内网时系统会询问权限，需要有人点击“允许”。
    say('如果弹出“查找本地网络上的设备”，请点击允许。')
    const input = { host: gateway, count: 3, interval_ms: 3000 }
    const { id } = await api('tasks', { plugin: 'custos.netdiag', action: 'ping', input })
    const done = await until(
      async () => {
        const t = await api('tasks/' + id)
        return ['queued', 'running'].includes(t.state) ? undefined : t
      },
      60,
      '完成任务',
    )
    log(JSON.stringify(done))
    if (done.state !== 'succeeded') throw new Error(done.error_message)
    return quality(done.result.rows[0])
  })
  await step('桌面 App：退出后任务继续', async () => {
    const input = { seconds: 20 }
    task = (await api('tasks', { plugin: 'custos.netdiag', action: 'traffic_usage', input })).id
    await sleep(1500)
    await quit()
    await sleep(1500)
    if (runtime()?.pid !== service) throw new Error('服务随 App 一起退出了')
    const { state } = await api('tasks/' + task)
    if (state !== 'running') throw new Error('任务状态为 ' + state)
  })
  await step('桌面 App：重新打开接回服务', async () => {
    await launch()
    await until(connected, 60, '重新连接')
    if (runtime().pid !== service) throw new Error('启动了新的服务')
    await api(`tasks/${task}/cancel`, null).catch(() => {})
  })
  await step('桌面 App：停止服务', async () => {
    await quit()
    await api('shutdown', null)
    await until(() => !runtime(), 25, '停止服务')
  })
  log(read('custosd.log') ?? '')
}

await finish()

/** 停止全部进程，打包结果，删除本次产生的其他文件。 */
async function finish() {
  if (finishing) return
  finishing = true
  await stopAll()
  say('\n===== 汇总')
  for (const { name, status, note } of results)
    say(`${status}\t${name}${note ? '\t' + note : ''}`)
  const failed = results.filter((r) => r.status === '失败').length
  await new Promise((resolve) => output.end(resolve))
  const packed = await new Promise((resolve) =>
    spawn('tar', ['-czf', archive, '-C', work, 'verify-result'], { stdio: 'inherit' })
      .on('error', () => resolve(false))
      .on('close', (code) => resolve(code === 0)),
  )
  console.log('\n' + (failed ? failed + ' 项失败。' : '没有失败项。'))
  if (packed) {
    console.log('请把这个文件发回：' + archive)
    console.log('日志已遮盖用户名、主机名和 MAC 地址；日志和截图含内网 IP，发送前可自行检查。')
  } else {
    remove(archive)
    console.log('打包失败，日志保留在 ' + folder)
  }
  process.exit(failed || !packed ? 1 : 0)
}
