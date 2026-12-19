/* C2c：compose on-disk 复检失败的前端修复提示。 */

import { describe, expect, it } from 'vitest'
import { ApiError, type Api } from './api'
import {
  DEFAULT_RUN_TIMEOUT_MS,
  DETACH_RUN_TIMEOUT_MS,
  LONG_RUN_PLAYBOOKS,
  composeRepairHint,
  createRuns,
  type RunRecord,
  type RunStep,
} from './runs'

const PREFIX = 'compose 内容复检未通过'
const REPAIR_TEXT = '需要手动修复'

function step(overrides: Partial<RunStep> = {}): RunStep {
  return { id: 'up', name: '启动项目', action: 'compose_up', status: 'failed', error: PREFIX + '：service `app` 不能使用 privileged。本次未执行 docker。', ...overrides }
}

function run(overrides: Partial<RunRecord> = {}): RunRecord {
  return {
    id: 'r_1',
    playbook_id: 'compose_up',
    playbook_name: '启动 Compose 项目',
    status: 'failed',
    dry_run: false,
    params: { project: 'myapp', file: '/var/lib/zaobot/compose/myapp/compose.yaml' },
    report: [step()],
    ...overrides,
  }
}

describe('composeRepairHint', () => {
  it('失败步骤 + 前缀 + params.file 时给出提示与目录', () => {
    const hint = composeRepairHint(run())
    expect(hint).not.toBeNull()
    expect(hint!.text).toContain(REPAIR_TEXT)
    expect(hint!.text).toContain('本次未执行 docker')
    expect(hint!.text).toContain('compose_apply')
    expect(hint!.dir).toBe('/var/lib/zaobot/compose/myapp')
  })

  it('宿主项目失败时提示不复用 compose_apply（面板不改写外部文件）', () => {
    const hint = composeRepairHint(
      run({ playbook_id: 'compose_host_up', params: { project: 'ext', file: '/srv/ext/docker-compose.prod.yml' } }),
    )
    expect(hint).not.toBeNull()
    expect(hint!.text).toContain('外部项目')
    expect(hint!.text).not.toContain('compose_apply')
    expect(hint!.dir).toBe('/srv/ext')
  })

  it('回滚失败（rollback_failed）同样触发', () => {
    const hint = composeRepairHint(
      run({ report: [step({ id: 'undo_up', status: 'rollback_failed' })] }),
    )
    expect(hint?.text).toContain(REPAIR_TEXT)
  })

  it('compose_pull 与 app_start 触发；app_start 没有 params.file 时 dir 为 null', () => {
    for (const action of ['compose_pull', 'app_start']) {
      const hint = composeRepairHint(
        run({ params: { app: 'whoami', instance: 'redis-2' }, report: [step({ action })] }),
      )
      expect(hint, action).not.toBeNull()
      expect(hint!.text).toContain(REPAIR_TEXT)
      expect(hint!.dir, action).toBeNull()
    }
  })

  it('其他错误、其他动作、非失败步骤都不出提示', () => {
    expect(composeRepairHint(run({ report: [step({ error: '路径不存在' })] }))).toBeNull()
    expect(composeRepairHint(run({ report: [step({ action: 'file_write' })] }))).toBeNull()
    expect(composeRepairHint(run({ report: [step({ status: 'ok', error: undefined })] }))).toBeNull()
    expect(
      composeRepairHint(run({ status: 'ok', report: [step({ status: 'ok', error: undefined })] })),
    ).toBeNull()
  })

  it('没有 file 或 file 没有父目录时 dir 为 null，提示不消失', () => {
    for (const params of [null, {}, { file: 'compose.yaml' }]) {
      const hint = composeRepairHint(run({ params }))
      expect(hint).not.toBeNull()
      expect(hint!.dir).toBeNull()
    }
  })

  it('params.file 不是字符串时不崩溃，dir 为 null', () => {
    const hint = composeRepairHint(run({ params: { file: 42 } }))
    expect(hint).not.toBeNull()
    expect(hint!.dir).toBeNull()
  })
})

/* ---------------- 长剧本客户端超时 ---------------- */

interface RunCall {
  method: string
  path: string
  body: unknown
  options?: { timeoutMs?: number }
}

/**
 * 只实现 post 的执行器假 api。answer 按调用顺序返回响应；
 * 记录 path / body / options，用来断言客户端超时。
 */
function fakeRunsApi(answer?: () => unknown) {
  const calls: RunCall[] = []
  const api = {
    post: async (path: string, body?: unknown, options?: { timeoutMs?: number }) => {
      calls.push({ method: 'POST', path, body, options })
      return answer ? answer() : { run: { status: 'ok' } }
    },
  } as unknown as Api
  return { api, calls }
}

describe('长剧本客户端超时', () => {
  const LONG_SAMPLE = ['app_deploy', 'site_restore', 'compose_up', 'db_dump', 'docker_cleanup']
  const SHORT_SAMPLE = ['site_create', 'service_restart']

  it('长剧本集合与后端 600–3600 秒剧本对齐，短剧本不在集合内', () => {
    for (const id of [
      'app_deploy', 'app_destroy', 'app_start', 'app_stop',
      'backup_dir', 'image_pull', 'docker_cleanup', 'site_backup', 'site_restore', 'db_dump', 'db_restore',
      'compose_apply', 'compose_up', 'compose_down', 'compose_pull',
      'compose_host_up', 'compose_host_down', 'compose_host_pull',
      'runtime_docker', 'runtime_php', 'runtime_node', 'runtime_nginx',
      'php_extension',
    ]) {
      expect(LONG_RUN_PLAYBOOKS.has(id), id).toBe(true)
    }
    for (const id of [...SHORT_SAMPLE, 'db_create', 'db_drop', 'image_remove', 'container_ctl']) {
      expect(LONG_RUN_PLAYBOOKS.has(id), id).toBe(false)
    }
  })

  it('长剧本未显式传 timeoutMs 时不设客户端上限', async () => {
    for (const id of LONG_SAMPLE) {
      const fake = fakeRunsApi()
      await createRuns({ api: fake.api }).execute(id, {})
      expect(fake.calls, id).toHaveLength(1)
      expect(fake.calls[0].path).toBe('/playbooks/' + id + '/run')
      expect(fake.calls[0].options).toEqual({ timeoutMs: 0 })
    }
  })

  it('短剧本未显式传 timeoutMs 时仍用默认 300000', async () => {
    for (const id of SHORT_SAMPLE) {
      const fake = fakeRunsApi()
      await createRuns({ api: fake.api }).execute(id, {})
      expect(fake.calls[0].options).toEqual({ timeoutMs: DEFAULT_RUN_TIMEOUT_MS })
    }
  })

  it('显式 timeoutMs 优先于长/短剧本规则', async () => {
    for (const id of [...LONG_SAMPLE, ...SHORT_SAMPLE]) {
      const fake = fakeRunsApi()
      await createRuns({ api: fake.api }).execute(id, {}, { timeoutMs: 1234 })
      expect(fake.calls[0].options, id).toEqual({ timeoutMs: 1234 })
    }
    // 短剧本显式 0（数据库页的既有写法）不能被默认值覆盖。
    const fake = fakeRunsApi()
    await createRuns({ api: fake.api }).execute('site_create', {}, { timeoutMs: 0 })
    expect(fake.calls[0].options).toEqual({ timeoutMs: 0 })
  })

  it('dryThenRun 的预演与执行两步都按剧本长度取超时', async () => {
    // 预演成功判据是 status === 'dry_run'，这里按调用顺序给 dry_run / ok。
    let stage = 0
    const dryThenRunLong = fakeRunsApi(() => ({ run: { status: stage++ === 0 ? 'dry_run' : 'ok' } }))
    const longOutcome = await createRuns({ api: dryThenRunLong.api }).dryThenRun('site_restore', {})
    expect(longOutcome.ok).toBe(true)
    expect(dryThenRunLong.calls.map((call) => call.options)).toEqual([
      { timeoutMs: 0 },
      { timeoutMs: 0 },
    ])

    let shortStage = 0
    const short = fakeRunsApi(() => ({ run: { status: shortStage++ === 0 ? 'dry_run' : 'ok' } }))
    await createRuns({ api: short.api }).dryThenRun('site_create', {})
    expect(short.calls.map((call) => call.options)).toEqual([
      { timeoutMs: DEFAULT_RUN_TIMEOUT_MS },
      { timeoutMs: DEFAULT_RUN_TIMEOUT_MS },
    ])

    // 显式覆盖同时作用于两步。
    let explicitStage = 0
    const explicit = fakeRunsApi(() => ({ run: { status: explicitStage++ === 0 ? 'dry_run' : 'ok' } }))
    await createRuns({ api: explicit.api }).dryThenRun('db_dump', {}, { timeoutMs: 1234 })
    expect(explicit.calls.map((call) => call.options)).toEqual([
      { timeoutMs: 1234 },
      { timeoutMs: 1234 },
    ])
  })

  it('runDirect 按剧本长度取超时', async () => {
    const long = fakeRunsApi()
    await createRuns({ api: long.api }).runDirect('compose_apply', {})
    expect(long.calls[0].options).toEqual({ timeoutMs: 0 })

    const short = fakeRunsApi()
    await createRuns({ api: short.api }).runDirect('db_create', {})
    expect(short.calls[0].options).toEqual({ timeoutMs: DEFAULT_RUN_TIMEOUT_MS })

    const explicit = fakeRunsApi()
    await createRuns({ api: explicit.api }).runDirect('compose_apply', {}, { timeoutMs: 1234 })
    expect(explicit.calls[0].options).toEqual({ timeoutMs: 1234 })
  })

  it('runDetached 长剧本仍只用短 detach 超时，只等排队响应', async () => {
    for (const id of ['app_deploy', 'db_restore']) {
      const fake = fakeRunsApi(() => ({ run: { status: 'queued' } }))
      const record = await createRuns({ api: fake.api }).runDetached(id, {})
      expect(record?.status, id).toBe('queued')
      expect(fake.calls[0].body, id).toMatchObject({ detach: true, dry_run: false })
      expect(fake.calls[0].options, id).toEqual({ timeoutMs: DETACH_RUN_TIMEOUT_MS })
      expect(DETACH_RUN_TIMEOUT_MS).toBe(15_000)
    }

    // 显式 timeoutMs 仍可覆盖 detach 的默认值。
    const explicit = fakeRunsApi(() => ({ run: { status: 'queued' } }))
    await createRuns({ api: explicit.api }).runDetached('app_deploy', {}, { timeoutMs: 1234 })
    expect(explicit.calls[0].options).toEqual({ timeoutMs: 1234 })
  })

  it('长剧本再认证重试的第二次请求仍不设客户端上限', async () => {
    let attempt = 0
    const fake = fakeRunsApi(() => {
      attempt += 1
      if (attempt === 1) {
        throw new ApiError({ kind: 'http', status: 400, message: '需要当前密码', code: 'reauth_required' })
      }
      return { run: { status: 'ok' } }
    })
    const runs = createRuns({ api: fake.api, reauth: { ask: async () => 'pw-1' } })
    await runs.execute('app_deploy', { app: 'whoami' })
    expect(fake.calls).toHaveLength(2)
    expect(fake.calls[0].options).toEqual({ timeoutMs: 0 })
    expect(fake.calls[1].options).toEqual({ timeoutMs: 0 })
    expect(fake.calls[1].body).toMatchObject({ password: 'pw-1' })
  })

  it('confirm 只随真实执行进 body；预演忽略', async () => {
    const direct = fakeRunsApi()
    await createRuns({ api: direct.api }).runDirect('container_remove', { name: 'db-1', force: false }, { confirm: 'db-1' })
    expect(direct.calls[0].body).toEqual({
      params: { name: 'db-1', force: 'false' },
      dry_run: false,
      confirm: 'db-1',
    })

    // 不传 confirm 时 body 里没有这个键（非 confirm_only 剧本的既有行为）。
    const plain = fakeRunsApi()
    await createRuns({ api: plain.api }).runDirect('container_ctl', { name: 'db-1', verb: 'start' })
    expect(plain.calls[0].body).not.toHaveProperty('confirm')

    // 预演即使误传 confirm 也不放进 body，与 password 同一语义。
    const dry = fakeRunsApi(() => ({ run: { status: 'dry_run' } }))
    await createRuns({ api: dry.api }).execute('volume_remove', { volume: 'data' }, { dry: true, confirm: 'data' })
    expect(dry.calls[0].body).toEqual({ params: { volume: 'data' }, dry_run: true })
    expect(dry.calls[0].body).not.toHaveProperty('confirm')

    // dryThenRun 不传 confirm 时两步都不带（confirm_only 的删除走 runDirect）。
    let stage = 0
    const both = fakeRunsApi(() => ({ run: { status: stage++ === 0 ? 'dry_run' : 'ok' } }))
    await createRuns({ api: both.api }).dryThenRun('docker_cleanup', { scope: 'dangling_images' })
    expect(both.calls[0].body).not.toHaveProperty('confirm')
    expect(both.calls[1].body).not.toHaveProperty('confirm')
  })

  it('dryThenRun 在再认证取消时抛错，且不会发起带口令的真实执行', async () => {
    let attempt = 0
    const fake = fakeRunsApi(() => {
      attempt += 1
      if (attempt === 1) return { run: { status: 'dry_run' } }
      throw new ApiError({ kind: 'http', status: 400, message: '需要当前密码', code: 'reauth_required' })
    })
    const runs = createRuns({ api: fake.api, reauth: { ask: async () => null } })
    await expect(
      runs.dryThenRun('app_deploy', { app: 'whoami' }),
    ).rejects.toThrow('已取消：需要当前密码')

    // 第 1 次预演；第 2 次真实请求被 reauth_required 拒绝后用户取消，没有第 3 次。
    expect(fake.calls).toHaveLength(2)
    expect(fake.calls[0].body).toMatchObject({ dry_run: true })
    expect(fake.calls[0].body).not.toHaveProperty('password')
    expect(fake.calls[1].body).toMatchObject({ dry_run: false })
    expect(fake.calls[1].body).not.toHaveProperty('password')
  })
})