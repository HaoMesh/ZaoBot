/* F-17 数据层：引擎/选择器/校验/备份命名/展示/错误分类的纯函数。 */

import { describe, expect, it } from 'vitest'
import { ApiError, type Api } from '@/lib/api'
import {
  MYSQL_GRANT_HOSTS,
  backupFileError,
  backupFileName,
  backupFormatHelp,
  backupSuffix,
  backupTimeText,
  connectionAddress,
  connectionBody,
  connectionChoices,
  connectionDraftFrom,
  connectionErrors,
  connectionPassText,
  dbCountText,
  dbDurationText,
  dbNameError,
  dbPageQuery,
  dbProcessStateText,
  dbQpsText,
  dbQueryPreview,
  dbRatioText,
  dbSecretError,
  dbSizeText,
  dbUserError,
  deleteDbBackup,
  emptyConnectionDraft,
  engineLabel,
  formatBytes,
  grantHostParam,
  grantHosts,
  hasErrors,
  localInstances,
  normalizeDbTab,
  normalizeEngine,
  probeErrorInfo,
  resolveSelection,
  selectionKey,
  type ConnectionDraft,
  type DbConnection,
} from './db'

const CONNECTIONS: DbConnection[] = [
  {
    id: 'd_app',
    engine: 'mysql',
    name: '应用库',
    host: '10.0.0.5',
    port: 3306,
    username: 'appuser',
    has_password: true,
  },
  {
    id: 'd_pg',
    engine: 'postgres',
    name: '报表库',
    socket: '/var/run/postgresql',
    host: '',
    port: 5432,
    username: 'postgres',
    has_password: false,
  },
]

const LOCAL = [
  { engine: 'mysql' as const, label: 'MySQL', version: '8.0.36', running: true },
  { engine: 'postgres' as const, label: 'PostgreSQL', version: '16', running: true },
]

describe('引擎与选择器', () => {
  it('引擎规范化与展示', () => {
    expect(normalizeEngine('MariaDB')).toBe('mysql')
    expect(normalizeEngine('postgresql')).toBe('postgres')
    expect(normalizeEngine('redis')).toBeNull()
    expect(engineLabel('mysql')).toBe('MySQL')
    expect(engineLabel('postgres')).toBe('PostgreSQL')
    expect(engineLabel('oracle')).toBe('oracle')
    expect(engineLabel(null)).toBe('—')
  })

  it('只列运行中的本机实例，同引擎只留第一个；客户端-only / 状态未知 / 已停止都不算', () => {
    expect(
      localInstances([
        { engine: 'mysql', present: true, running: true },
        { engine: 'mysql', present: false, running: true },
        { engine: 'mysql', present: true, running: true },
        { engine: 'postgres', present: true, running: null },
        { engine: 'postgres', present: true, running: false },
        { engine: 'postgres', present: true, running: true },
        { engine: 'redis', running: true },
      ]).map((item) => item.engine),
    ).toEqual(['mysql', 'postgres'])
    expect(localInstances([{ engine: 'mysql', present: true, running: null }])).toEqual([])
    expect(localInstances([{ engine: 'mysql', present: true }])).toEqual([])
    expect(localInstances([{ engine: 'mysql', present: true, running: false }])).toEqual([])
    expect(localInstances([{ engine: 'mysql', present: true, running: true }])).toEqual([
      { engine: 'mysql', label: 'MySQL', version: null, running: true },
    ])
    expect(localInstances(null)).toEqual([])
  })

  it('选择器列出本机两种引擎与远程连接', () => {
    const choices = connectionChoices(LOCAL, CONNECTIONS)
    expect(choices.map((item) => item.key)).toEqual([
      'local|mysql',
      'local|postgres',
      'd_app|mysql',
      'd_pg|postgres',
    ])
    expect(choices[0].label).toBe('本机 MySQL')
    expect(choices[2]).toMatchObject({ connection: 'd_app', label: '应用库', isLocal: false })
  })

  it('resolveSelection：默认 local、引擎指定、远程 id、非法回退', () => {
    const choices = connectionChoices(LOCAL, CONNECTIONS)
    expect(resolveSelection(choices, undefined, undefined).selection).toMatchObject({
      connection: 'local',
      engine: 'mysql',
    })
    expect(resolveSelection(choices, 'local', 'postgres')).toMatchObject({
      fellBack: false,
      selection: { connection: 'local', engine: 'postgres' },
    })
    expect(resolveSelection(choices, 'd_pg', null)).toMatchObject({
      fellBack: false,
      selection: { connection: 'd_pg', engine: 'postgres' },
    })
    expect(resolveSelection(choices, 'd_missing', null).fellBack).toBe(true)
    expect(resolveSelection(choices, 'd_missing', null).selection).toMatchObject({ connection: 'local' })
    expect(resolveSelection(choices, 'local', 'redis').fellBack).toBe(true)
    expect(resolveSelection([], 'local', null)).toEqual({ selection: null, fellBack: false })
  })

  it('选择器 key 能区分 local 的两种引擎', () => {
    expect(
      selectionKey({ connection: 'local', engine: 'postgres', label: '', isLocal: true }),
    ).toBe('local|postgres')
    expect(
      selectionKey({ connection: 'd_app', engine: 'mysql', label: '', isLocal: false }),
    ).toBe('d_app|mysql')
    expect(selectionKey(null)).toBe('')
  })

  it('页面地址：缺省干净，local PG 带 engine，远程带 connection', () => {
    expect(
      dbPageQuery({ connection: 'local', engine: 'mysql', label: '', isLocal: true }, 'databases'),
    ).toEqual({})
    expect(
      dbPageQuery({ connection: 'local', engine: 'postgres', label: '', isLocal: true }, 'users'),
    ).toEqual({ engine: 'postgres', tab: 'users' })
    expect(
      dbPageQuery({ connection: 'd_app', engine: 'mysql', label: '', isLocal: false }, 'backups'),
    ).toEqual({ connection: 'd_app', tab: 'backups' })
    expect(
      dbPageQuery({ connection: 'local', engine: 'mysql', label: '', isLocal: true }, 'databases', {
        keepConnection: true,
      }),
    ).toEqual({ connection: 'local' })
    expect(normalizeDbTab('backups')).toBe('backups')
    expect(normalizeDbTab('diagnostics')).toBe('diagnostics')
    expect(normalizeDbTab('nope')).toBe('databases')
  })
})

describe('标识符与口令校验', () => {
  it('库名：MySQL 允许大写，PG 只允许小写；都不接受连字符', () => {
    expect(dbNameError('mysql', 'App_db1')).toBeNull()
    expect(dbNameError('mysql', 'bad-name')).toContain('连字符')
    expect(dbNameError('mysql', '')).toContain('不能为空')
    expect(dbNameError('mysql', 'a'.repeat(65))).toContain('64')
    expect(dbNameError('postgres', 'lower_db')).toBeNull()
    expect(dbNameError('postgres', 'AppDB')).toContain('小写')
    expect(dbNameError('postgres', 'a$b')).toContain('小写')
  })

  it('用户名：上限 32，PG 只允许小写', () => {
    expect(dbUserError('mysql', 'AppUser')).toBeNull()
    expect(dbUserError('mysql', 'a'.repeat(33))).toContain('32')
    expect(dbUserError('postgres', 'AppUser')).toContain('小写')
    expect(dbUserError('postgres', 'app_user')).toBeNull()
  })

  it('用户口令：8-64 与限定字符集', () => {
    expect(dbSecretError('Abcd1234')).toBeNull()
    expect(dbSecretError('Aa1!@#%^&*()_+-=')).toBeNull()
    expect(dbSecretError('short')).toContain('8 到 64')
    expect(dbSecretError('a'.repeat(65))).toContain('8 到 64')
    expect(dbSecretError("bad'quote1")).toContain('只能包含')
    expect(dbSecretError('bad\\slash1')).toContain('只能包含')
  })
})

describe('连接表单', () => {
  const draft = (patch: Partial<ConnectionDraft> = {}): ConnectionDraft => ({
    ...emptyConnectionDraft('mysql'),
    name: '生产库',
    host: '10.0.0.5',
    port: '3306',
    username: 'appuser',
    pass: '{{SECRET_2xample1}}',
    ...patch,
  })

  it('必填、端口范围、字符集、socket 绝对路径', () => {
    expect(connectionErrors(draft())).toEqual({})
    expect(hasErrors(connectionErrors(draft()))).toBe(false)
    const empty = connectionErrors(draft({ name: '', username: '', host: '' }))
    expect(empty.name).toBeTruthy()
    expect(empty.username).toBeTruthy()
    expect(empty.host).toBeTruthy()
    expect(connectionErrors(draft({ port: '0' })).port).toBeTruthy()
    expect(connectionErrors(draft({ port: '70000' })).port).toBeTruthy()
    expect(connectionErrors(draft({ port: '33a' })).port).toBeTruthy()
    expect(connectionErrors(draft({ socket: 'run/mysqld.sock' })).socket).toBeTruthy()
    expect(connectionErrors(draft({ host: '-oops' })).host).toBeTruthy()
    expect(connectionErrors(draft({ username: '-root' })).username).toBeTruthy()
    expect(connectionErrors(draft({ pass: 'a\nb' })).pass).toBeTruthy()
    expect(hasErrors(connectionErrors(draft({ port: 'x' })))).toBe(true)
    /* socket 可替代 host。 */
    expect(connectionErrors(draft({ host: '', socket: '/run/mysqld/mysqld.sock' })).host).toBeUndefined()
  })

  it('请求体：新建发送空口令，编辑留空就不发送', () => {
    const body = connectionBody(draft(), { editing: false })
    expect(body).toEqual({
      engine: 'mysql',
      name: '生产库',
      host: '10.0.0.5',
      port: 3306,
      username: 'appuser',
      password: '{{SECRET_2xample1}}',
    })
    const edit = connectionBody(draft({ pass: '' }), { editing: true })
    expect(edit).not.toHaveProperty('password')
    const editWithPass = connectionBody(draft({ pass: 'NewSecret1' }), { editing: true })
    expect(editWithPass.password).toBe('NewSecret1')
    const socket = connectionBody(
      draft({ socket: '/run/mysqld/mysqld.sock' }),
      { editing: false },
    )
    expect(socket.socket).toBe('/run/mysqld/mysqld.sock')
  })

  it('编辑预填不携带口令，只有 has_* 标记', () => {
    const from = connectionDraftFrom(CONNECTIONS[0])
    expect(from).toMatchObject({ engine: 'mysql', name: '应用库', host: '10.0.0.5', port: '3306', username: 'appuser', pass: '' })
    expect(connectionDraftFrom(CONNECTIONS[1]).socket).toBe('/var/run/postgresql')
    expect(connectionPassText(CONNECTIONS[0])).toBe('已保存')
    expect(connectionPassText(CONNECTIONS[1])).toBe('—')
    expect(connectionAddress(CONNECTIONS[0])).toBe('10.0.0.5:3306')
    expect(connectionAddress(CONNECTIONS[1])).toBe('/var/run/postgresql')
    expect(connectionAddress(null)).toBe('—')
  })

  it('MySQL 主机枚举是后端支持的四项；PG 没有 host', () => {
    expect(MYSQL_GRANT_HOSTS.map((item) => item.value)).toEqual(['localhost', 'loopback', '::1', 'any'])
    expect(MYSQL_GRANT_HOSTS[3].warn).toBe(true)
    expect(grantHosts('mysql')).toHaveLength(4)
    expect(grantHosts('postgres')).toEqual([])
    expect(grantHostParam('localhost')).toBe('localhost')
    expect(grantHostParam('')).toBe('localhost')
    expect(grantHostParam('127.0.0.1')).toBe('loopback')
    expect(grantHostParam('::1')).toBe('::1')
    expect(grantHostParam('%')).toBe('any')
    expect(grantHostParam('10.0.0.7')).toBeNull()
  })
})

describe('备份与展示', () => {
  it('备份文件名带引擎后缀（MySQL 未压缩 .sql，PG .dump）', () => {
    const at = new Date(2026, 10, 23, 10, 15, 0)
    expect(backupFileName('mysql', 'appdb', at)).toBe('appdb-20261123-101500.sql')
    expect(backupFileName('postgres', 'appdb', at)).toBe('appdb-20261123-101500.dump')
    expect(backupSuffix('mysql')).toBe('.sql')
    expect(backupSuffix('postgres')).toBe('.dump')
    expect(backupFileError('mysql', 'appdb-1.sql')).toBeNull()
    expect(backupFileError('mysql', 'appdb-1.dump')).toContain('.sql')
    expect(backupFileError('postgres', 'appdb-1.dump')).toBeNull()
    expect(backupFileError('postgres', 'appdb-1.sql')).toContain('.dump')
    expect(backupFileError('mysql', '../x.sql')).toContain('不能包含')
    expect(backupFileError('mysql', 'x\\y.sql')).toContain('不能包含')
    expect(backupFileError('mysql', '..')).toContain('. 或 ..')
    expect(backupFileError('mysql', '')).toContain('不能为空')
  })

  it('备份格式说明与后缀一致', () => {
    expect(backupFormatHelp('mysql')).toContain('未压缩')
    expect(backupFormatHelp('mysql')).toContain('.sql')
    expect(backupFormatHelp('mysql')).not.toContain('gzip 压缩')
    expect(backupFormatHelp('postgres')).toContain('自定义格式')
    expect(backupFormatHelp('postgres')).toContain('.dump')
  })

  it('deleteDbBackup：DELETE 路径、engine/database query 与 confirm body', async () => {
    const calls: Array<{
      path: string
      body?: unknown
      options?: { query?: Record<string, unknown> }
    }> = []
    const api = {
      del: (path: string, body?: unknown, options?: { query?: Record<string, unknown> }) => {
        calls.push({ path, body, options })
        return Promise.resolve({ ok: true })
      },
    } as unknown as Api
    await expect(deleteDbBackup(api, 'd_app', 'mysql', 'appdb', 'appdb-1.sql')).resolves.toEqual({
      ok: true,
    })
    expect(calls).toEqual([
      {
        path: '/db/d_app/backups/appdb-1.sql',
        body: { confirm: 'appdb-1.sql' },
        options: { query: { engine: 'mysql', database: 'appdb' } },
      },
    ])
  })

  it('大小：未知显示 —，0 字节不冒充未知', () => {
    expect(dbSizeText(undefined)).toBe('—')
    expect(dbSizeText(null)).toBe('—')
    expect(dbSizeText(Number.NaN)).toBe('—')
    expect(dbSizeText(0)).toBe('0 B')
    expect(dbSizeText(512)).toBe('512 B')
    expect(dbSizeText(1024)).toBe('1.0 KB')
    expect(dbSizeText(1048576)).toBe('1.0 MB')
    expect(formatBytes(1536)).toBe('1.5 KB')
  })

  it('时间：0/未知显示 —', () => {
    expect(backupTimeText(undefined)).toBe('—')
    expect(backupTimeText(0)).toBe('—')
    expect(backupTimeText(1700000000)).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
  })

  it('probe 错误按 kind 分类', () => {
    const auth = probeErrorInfo(
      new ApiError({
        kind: 'http',
        status: 503,
        message: '数据库认证失败',
        hint: '检查连接凭证',
        body: { kind: 'auth', error: '数据库认证失败', hint: '检查连接凭证' },
      }),
    )
    expect(auth.kind).toBe('auth')
    expect(auth.text).toContain('认证失败')
    expect(auth.text).toContain('检查连接凭证')
    const down = probeErrorInfo(
      new ApiError({ kind: 'http', status: 503, message: '数据库不可用', body: { kind: 'unavailable' } }),
    )
    expect(down.text).toContain('服务没启动')
    expect(probeErrorInfo(new ApiError({ kind: 'http', status: 404, message: '找不到', body: { kind: 'not_found' } })).text).toBe(
      '找不到数据库连接',
    )
    expect(probeErrorInfo(new Error('boom')).text).toBe('boom')
  })
})

describe('诊断展示', () => {
  it('计数/比率/QPS/时长：未知显示 —，不伪造 0', () => {
    expect(dbCountText(0)).toBe('0')
    expect(dbCountText(null)).toBe('—')
    expect(dbCountText('nope')).toBe('—')
    expect(dbRatioText(0)).toBe('0.0%')
    expect(dbRatioText(0.9876)).toBe('98.8%')
    expect(dbRatioText(2)).toBe('100.0%')
    expect(dbRatioText(null)).toBe('—')
    expect(dbQpsText(5.25)).toBe('5.25')
    expect(dbQpsText(null)).toBe('—')
    expect(dbDurationText(90_061)).toBe('1 天 1 小时')
    expect(dbDurationText(0)).toBe('0 秒')
    expect(dbDurationText(null)).toBe('—')
  })

  it('query 预览按字符截断，完整值留给 title', () => {
    expect(dbQueryPreview('SELECT 1')).toBe('SELECT 1')
    const preview = dbQueryPreview('x'.repeat(200), 120)
    expect(Array.from(preview)).toHaveLength(121)
    expect(preview.endsWith('…')).toBe(true)
    expect(dbQueryPreview(null)).toBe('')
  })

  it('进程状态列合并 command 与 state', () => {
    expect(dbProcessStateText({ id: '1', command: 'Query', state: 'Sending data' })).toBe(
      'Query · Sending data',
    )
    expect(dbProcessStateText({ id: '1', command: 'Sleep', state: null })).toBe('Sleep')
    expect(dbProcessStateText({ id: '1', command: null, state: null })).toBe('—')
  })
})