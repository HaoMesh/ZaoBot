/* F-08a 通用运行对话框：参数控件、校验、预演→执行、危险确认、失败停在
 * 对话框、敏感参数与后端 400 的就地错误。 */

import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { MemoryRouter, useLocation } from 'react-router'
import { useState } from 'react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '@/lib/api'
import type { RunRecord } from '@/lib/runs'
import type { Playbook } from '@/lib/automation'

const env = vi.hoisted(() => ({
  services: null as unknown,
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/services', () => ({ useServices: () => env.services }))
vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { PlaybookRunDialog } from './playbook-run-dialog'

const PLAYBOOK: Playbook = {
  id: 'probe',
  name: '沙箱探针',
  description: '只读检查目录',
  builtin: true,
  params: [
    { name: 'dir', label: '目录', kind: 'path', required: true, default: '/tmp', help: '必须是绝对路径' },
    { name: 'keep', label: '保留份数', kind: 'int', default: '7' },
    { name: 'flag', label: '开关', kind: 'bool', default: 'false' },
    { name: 'unit', label: '单元', kind: 'unit', default: 'nginx' },
  ],
  steps: [{ id: 'look', action: 'dir_stat' }],
}

const SECRET_PLAYBOOK: Playbook = {
  ...PLAYBOOK,
  id: 'secret_probe',
  params: [
    { name: 'token', label: '访问口令', kind: 'string', sensitive: true, default: 'builtin-secret' },
    { name: 'dir', label: '目录', kind: 'path', required: true, default: '/tmp' },
  ],
}

const SECRET_KIND_PLAYBOOK: Playbook = {
  ...PLAYBOOK,
  id: 'secret_kind_probe',
  params: [
    {
      name: 'password',
      label: '初始口令',
      kind: 'secret',
      required: true,
      default: 'DefaultX0yn5m24',
    },
  ],
}

const DANGER_PLAYBOOK: Playbook = { ...PLAYBOOK, id: 'danger_probe', name: '危险探针', danger: true }

const REAUTH_PLAYBOOK: Playbook = {
  ...PLAYBOOK,
  id: 'reauth_probe',
  name: '再认证探针',
  requires_reauth: true,
}

function dryRun(overrides: Partial<RunRecord> = {}): RunRecord {
  return {
    id: 'r_dry',
    playbook_id: 'probe',
    playbook_name: '沙箱探针',
    status: 'dry_run',
    dry_run: true,
    started_at: 100,
    finished_at: 101,
    report: [
      { id: 'look', name: '查看目录', status: 'ok', duration_ms: 3, text: '目录存在', plan: ['stat /tmp'] },
    ],
    ...overrides,
  }
}

function realRun(overrides: Partial<RunRecord> = {}): RunRecord {
  return {
    id: 'r_real',
    playbook_id: 'probe',
    playbook_name: '沙箱探针',
    status: 'ok',
    dry_run: false,
    started_at: 100,
    finished_at: 102,
    report: [
      { id: 'look', name: '查看目录', status: 'ok', duration_ms: 5, text: '目录存在' },
    ],
    ...overrides,
  }
}

function fakeRuns() {
  return {
    execute: vi.fn(),
    dryThenRun: vi.fn(),
    runDirect: vi.fn(),
    get: vi.fn(),
  }
}

function setup(playbook: Playbook, runs = fakeRuns(), onFinished = vi.fn()) {
  env.services = { status: 'authed', runs, api: {} }
  function View() {
    const [open, setOpen] = useState(true)
    const location = useLocation()
    return (
      <div>
        <button type="button" onClick={() => setOpen(true)}>重开</button>
        <output aria-label="当前位置">{location.pathname + location.search}</output>
        <PlaybookRunDialog
          open={open}
          playbook={playbook}
          mode="dry"
          onOpenChange={setOpen}
          onFinished={onFinished}
        />
      </div>
    )
  }
  const view = render(
    <MemoryRouter initialEntries={['/']}>
      <View />
    </MemoryRouter>,
  )
  return { ...view, runs, onFinished }
}

async function fillDir(user: ReturnType<typeof userEvent.setup>, value = '/tmp/zaobot-smoke-fixture') {
  const input = screen.getByLabelText(/^目录/)
  await user.clear(input)
  await user.type(input, value)
}

describe('PlaybookRunDialog', () => {
  beforeEach(() => {
    env.toast.success.mockClear()
    env.toast.error.mockClear()
  })

  it('按 ParamKind 生成控件：path/int/bool/unit + select(choice)', async () => {
    const choiceBook: Playbook = {
      ...PLAYBOOK,
      params: [
        { name: 'mode', label: '模式', kind: 'choice', options: ['fast', 'safe'], required: true },
      ],
    }
    setup(choiceBook)
    const select = screen.getByLabelText(/模式/) as HTMLSelectElement
    expect(select.tagName).toBe('SELECT')
    expect(within(select).getByRole('option', { name: 'fast' })).toBeInTheDocument()
    expect(within(select).getByRole('option', { name: 'safe' })).toBeInTheDocument()
  })

  it('path/int/unit 输入、bool 开关与必填标记', async () => {
    const user = userEvent.setup()
    setup(PLAYBOOK)
    const dir = screen.getByLabelText(/^目录/) as HTMLInputElement
    expect(dir.value).toBe('/tmp')
    expect(dir.getAttribute('aria-invalid')).toBeNull()
    const keep = screen.getByLabelText(/保留份数/) as HTMLInputElement
    expect(keep.type).toBe('number')
    const unit = screen.getByLabelText(/单元/) as HTMLInputElement
    expect(unit.className).toContain('mono')
    const flag = screen.getByRole('switch')
    expect(flag).toHaveAttribute('data-state', 'unchecked')
    await user.click(flag)
    expect(flag).toHaveAttribute('data-state', 'checked')
  })

  it('敏感参数：初值空、autocomplete=new-password、说明不回显历史值', async () => {
    const user = userEvent.setup()
    setup(SECRET_PLAYBOOK)
    const token = screen.getByLabelText(/访问口令/) as HTMLInputElement
    expect(token.type).toBe('password')
    expect(token.value).toBe('')
    expect(token.getAttribute('autocomplete')).toBe('new-password')
    expect(screen.getByText(/只由本人在此填写/)).toBeInTheDocument()
    expect(document.body.textContent).not.toContain('builtin-secret')

    await user.type(token, 'typed-secret')
    await user.click(screen.getByRole('button', { name: '关闭' }))
    await user.click(screen.getByRole('button', { name: '重开' }))
    const reopened = screen.getByLabelText(/访问口令/) as HTMLInputElement
    expect(reopened.value).toBe('')
  })

  it('前端校验就地显示：必填、绝对路径；不发请求', async () => {
    const user = userEvent.setup()
    const { runs } = setup(PLAYBOOK)
    await user.clear(screen.getByLabelText(/^目录/))
    await user.click(screen.getByRole('button', { name: '预演' }))
    expect(screen.getByText('必填')).toBeInTheDocument()
    expect(runs.execute).not.toHaveBeenCalled()

    await fillDir(user, 'relative/path')
    await user.click(screen.getByRole('button', { name: '预演' }))
    expect(await screen.findByText(/路径必须是绝对路径/)).toBeInTheDocument()
    expect(runs.execute).not.toHaveBeenCalled()
    expect(document.activeElement).toBe(screen.getByLabelText(/^目录/))
  })

  it('kind:secret 隐式敏感：口令框、初值空、提交后清空、不进正文', async () => {
    const user = userEvent.setup()
    const { runs } = setup(SECRET_KIND_PLAYBOOK)
    runs.execute.mockResolvedValue(dryRun({ playbook_id: 'secret_kind_probe' }))
    const input = screen.getByLabelText(/初始口令/) as HTMLInputElement
    expect(input.type).toBe('password')
    expect(input.value).toBe('')
    expect(input.getAttribute('autocomplete')).toBe('new-password')
    expect(document.body.textContent).not.toContain('DefaultX0yn5m24')
    expect(document.body.innerHTML).not.toContain('DefaultX0yn5m24')

    await user.type(input, 'SentinelTxn2nduo')
    await user.click(screen.getByRole('button', { name: '预演' }))
    await screen.findByText('预演结果')
    const [id, params] = runs.execute.mock.calls[0]
    expect(id).toBe('secret_kind_probe')
    expect(params).toEqual({ password: 'SentinelTxn2nduo' })
    /* 预演结束后也清空：口令只属于那一次请求。 */
    expect(input.value).toBe('')
    expect(document.body.textContent).not.toContain('SentinelTxn2nduo')
    expect(document.body.innerHTML).not.toContain('SentinelTxn2nduo')
  })

  it('预演成功：显示预演结果、步骤轨与计划，参数以字符串提交', async () => {
    const user = userEvent.setup()
    const { runs, onFinished } = setup(PLAYBOOK)
    runs.execute.mockResolvedValue(dryRun())
    await user.click(screen.getByRole('button', { name: '预演' }))
    expect(await screen.findByText('预演结果')).toBeInTheDocument()
    expect(screen.getByText('查看目录')).toBeInTheDocument()
    expect(screen.getByText('stat /tmp')).toBeInTheDocument()
    expect(screen.getByText(/未改动系统/)).toBeInTheDocument()
    expect(runs.execute).toHaveBeenCalledWith(
      'probe',
      expect.objectContaining({ dir: '/tmp', keep: '7', flag: 'false', unit: 'nginx' }),
      expect.objectContaining({ dry: true }),
    )
    expect(env.toast.success).toHaveBeenCalledWith('预演完成')
    expect(onFinished).toHaveBeenCalledWith(expect.objectContaining({ id: 'r_dry' }))
  })

  it('执行走 dryThenRun（先预演后执行），显示真实报告并清空敏感值', async () => {
    const user = userEvent.setup()
    const { runs, onFinished } = setup(SECRET_PLAYBOOK)
    runs.dryThenRun.mockResolvedValue({ ok: true, stage: 'run', run: realRun({ params: { token: '<redacted>', dir: '/tmp' }, report: [{ id: 'look', name: '查看目录', status: 'ok', text: 'ok' }], playbook_id: 'secret_probe', playbook_name: '沙箱探针' }) })
    const token = screen.getByLabelText(/访问口令/) as HTMLInputElement
    await user.type(token, 'SENTINEL-SECRET-987')
    await user.click(screen.getByRole('button', { name: '执行' }))
    await waitFor(() => expect(runs.dryThenRun).toHaveBeenCalledTimes(1))
    expect(runs.dryThenRun.mock.calls[0][0]).toBe('secret_probe')
    expect(runs.dryThenRun.mock.calls[0][1]).toMatchObject({ token: 'SENTINEL-SECRET-987', dir: '/tmp' })
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    expect(env.toast.success).toHaveBeenCalledWith('执行完成')
    expect(onFinished).toHaveBeenCalled()
    // 执行后敏感值从表单清空，且界面文本不出现明文（请求体必须携带真实值）。
    expect((screen.getByLabelText(/访问口令/) as HTMLInputElement).value).toBe('')
    expect(document.body.textContent).not.toContain('SENTINEL-SECRET-987')
  })

  it('danger 剧本执行前必须确认；取消不发请求', async () => {
    const user = userEvent.setup()
    const { runs } = setup(DANGER_PLAYBOOK)
    await user.click(screen.getByRole('button', { name: '执行' }))
    expect(await screen.findByRole('dialog', { name: /执行「危险探针」/ })).toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '取消' }))
    expect(runs.dryThenRun).not.toHaveBeenCalled()

    await user.click(screen.getByRole('button', { name: '执行' }))
    await user.click(await screen.findByRole('button', { name: '确认执行' }))
    await waitFor(() => expect(runs.dryThenRun).toHaveBeenCalledTimes(1))
  })

  it('执行失败停在对话框：失败步骤、原因与完整报告都在', async () => {
    const user = userEvent.setup()
    const { runs } = setup(PLAYBOOK)
    runs.dryThenRun.mockResolvedValue({
      ok: false,
      stage: 'run',
      run: realRun({
        status: 'failed',
        report: [
          { id: 'look', name: '查看目录', status: 'ok', text: '目录存在' },
          { id: 'pack', name: '打包', status: 'failed', error: '磁盘已满', plan: ['tar -czf x'] },
          { id: 'clean', name: '清理', status: 'skipped' },
        ],
      }),
    })
    await user.click(screen.getByRole('button', { name: '执行' }))
    expect((await screen.findAllByText(/执行失败/)).length).toBeGreaterThan(0)
    expect((await screen.findAllByText(/打包：磁盘已满/)).length).toBeGreaterThan(0)
    expect(screen.getByText('打包')).toBeInTheDocument()
    expect(screen.getByText('已跳过')).toBeInTheDocument()
    expect(screen.getByText('执行结果')).toBeInTheDocument()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
  })

  it('预演失败停在对话框，不进入真实执行', async () => {
    const user = userEvent.setup()
    const { runs } = setup(PLAYBOOK)
    runs.dryThenRun.mockResolvedValue({
      ok: false,
      stage: 'dry',
      run: dryRun({ status: 'failed', report: [{ id: 'look', name: '查看目录', status: 'failed', error: '路径不存在' }] }),
    })
    await user.click(screen.getByRole('button', { name: '执行' }))
    expect(await screen.findByText(/预演没有通过，未改动系统/)).toBeInTheDocument()
    expect((await screen.findAllByText(/路径不存在/)).length).toBeGreaterThan(0)
    expect(runs.execute).not.toHaveBeenCalled()
    expect(runs.runDirect).not.toHaveBeenCalled()
  })

  it('后端 400 参数错误就地显示并保留原文', async () => {
    const user = userEvent.setup()
    const { runs } = setup(PLAYBOOK)
    runs.execute.mockRejectedValue(
      new ApiError({ kind: 'http', status: 400, message: '参数 `dir`：路径不能含 ..', hint: '换一个目录' }),
    )
    await user.click(screen.getByRole('button', { name: '预演' }))
    expect((await screen.findAllByText(/路径不能含 \.\./)).length).toBeGreaterThan(0)
    expect(screen.getByText('请求被拒绝')).toBeInTheDocument()
    expect(screen.getAllByText(/换一个目录/).length).toBeGreaterThan(0)
  })

  it('复制报告写入步骤与状态，不写敏感值', async () => {
    const user = userEvent.setup()
    const writeText = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
    const { runs } = setup(SECRET_PLAYBOOK)
    runs.execute.mockResolvedValue(dryRun({
      playbook_id: 'secret_probe',
      params: { token: '<redacted>', dir: '/tmp' },
    }))
    await user.type(screen.getByLabelText(/访问口令/), 'COPY-SECRET-1')
    await user.click(screen.getByRole('button', { name: '预演' }))
    await screen.findByText('预演结果')
    await user.click(screen.getByRole('button', { name: '复制报告' }))
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1))
    const text = String(writeText.mock.calls[0][0])
    expect(text).toContain('预演结果：沙箱探针')
    expect(text).toContain('查看目录 [成功]')
    expect(text).toContain('token=<redacted>')
    expect(text).not.toContain('COPY-SECRET-1')
    expect(env.toast.success).toHaveBeenCalledWith('报告已复制')
  })

  it('连点预演只发一个请求', async () => {
    const user = userEvent.setup()
    const { runs } = setup(PLAYBOOK)
    let release: (run: RunRecord) => void = () => {}
    runs.execute.mockImplementation(() => new Promise((resolve) => { release = resolve }))
    const button = screen.getByRole('button', { name: '预演' })
    await user.click(button)
    await user.click(button)
    expect(runs.execute).toHaveBeenCalledTimes(1)
    expect(button).toBeDisabled()
    await act(async () => {
      release(dryRun())
    })
    await screen.findByText('预演结果')
  })

  it('Esc 关闭对话框（空闲时）', async () => {
    const user = userEvent.setup()
    setup(PLAYBOOK)
    await user.keyboard('{Escape}')
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  /* ---------------- C2b 危险剧本 step-up ---------------- */

  it('requires_reauth：显示当前密码框（type=password、autocomplete=off）', () => {
    setup(REAUTH_PLAYBOOK)
    const password = screen.getByLabelText('当前密码') as HTMLInputElement
    expect(password.type).toBe('password')
    expect(password.getAttribute('autocomplete')).toBe('off')
    expect(password.getAttribute('spellcheck')).toBe('false')
    expect(screen.getByText('需再认证')).toBeInTheDocument()
  })

  it('普通剧本不显示密码框', () => {
    setup(PLAYBOOK)
    expect(screen.queryByLabelText('当前密码')).toBeNull()
  })

  it('空密码就地提示，不发真实执行请求', async () => {
    const user = userEvent.setup()
    const { runs } = setup(REAUTH_PLAYBOOK)
    await user.click(screen.getByRole('button', { name: '执行' }))
    await user.click(await screen.findByRole('button', { name: '确认执行' }))
    expect(await screen.findByText('请输入当前密码')).toBeInTheDocument()
    expect(runs.dryThenRun).not.toHaveBeenCalled()
    expect(screen.getByRole('dialog')).toBeInTheDocument()
  })

  it('执行把密码只放进 dryThenRun 选项，并在结束后清空输入框', async () => {
    const user = userEvent.setup()
    const { runs } = setup(REAUTH_PLAYBOOK)
    runs.dryThenRun.mockResolvedValue({ ok: true, stage: 'run', run: realRun({ playbook_id: 'reauth_probe' }) })
    const password = screen.getByLabelText('当前密码') as HTMLInputElement
    await user.type(password, 'SENTINEL-REAUTH-PW')
    await user.click(screen.getByRole('button', { name: '执行' }))
    await user.click(await screen.findByRole('button', { name: '确认执行' }))
    await waitFor(() => expect(runs.dryThenRun).toHaveBeenCalledTimes(1))
    expect(runs.dryThenRun.mock.calls[0][2]).toMatchObject({ password: 'SENTINEL-REAUTH-PW' })
    expect(await screen.findByText('执行结果')).toBeInTheDocument()
    expect(password.value).toBe('')
    expect(document.body.textContent).not.toContain('SENTINEL-REAUTH-PW')
    expect(document.body.innerHTML).not.toContain('SENTINEL-REAUTH-PW')
  })

  it('预演永不带密码，结束后也清空输入框', async () => {
    const user = userEvent.setup()
    const { runs } = setup(REAUTH_PLAYBOOK)
    runs.execute.mockResolvedValue(dryRun({ playbook_id: 'reauth_probe' }))
    const password = screen.getByLabelText('当前密码') as HTMLInputElement
    await user.type(password, 'DRY-SHOULD-NOT-SEND')
    await user.click(screen.getByRole('button', { name: '预演' }))
    await screen.findByText('预演结果')
    expect(runs.execute).toHaveBeenCalledTimes(1)
    expect(runs.execute.mock.calls[0][2]).toMatchObject({ dry: true })
    expect(runs.execute.mock.calls[0][2]).not.toHaveProperty('password')
    expect(password.value).toBe('')
    expect(document.body.textContent).not.toContain('DRY-SHOULD-NOT-SEND')
  })

  it('reauth_failed：对话框不关、字段旁显示错误、不显示成功 toast、密码清空', async () => {
    const user = userEvent.setup()
    const { runs } = setup(REAUTH_PLAYBOOK)
    runs.dryThenRun.mockRejectedValue(
      new ApiError({ kind: 'http', status: 400, message: '当前密码不正确', code: 'reauth_failed' }),
    )
    const password = screen.getByLabelText('当前密码') as HTMLInputElement
    await user.type(password, 'WRONG-PW')
    await user.click(screen.getByRole('button', { name: '执行' }))
    await user.click(await screen.findByRole('button', { name: '确认执行' }))
    expect((await screen.findAllByText('当前密码不正确')).length).toBeGreaterThan(0)
    expect(screen.getByRole('dialog')).toBeInTheDocument()
    expect(password.value).toBe('')
    expect(env.toast.success).not.toHaveBeenCalled()
  })
})