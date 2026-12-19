/* C2c：执行结果对话框显示 compose on-disk 复检失败的修复提示与文件页链接。 */

import { render, screen } from '@testing-library/react'
import { MemoryRouter, useLocation } from 'react-router'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import type { RunRecord } from '@/lib/runs'

const env = vi.hoisted(() => ({
  toast: { success: vi.fn(), error: vi.fn() },
}))

vi.mock('@/lib/toast', () => ({ toast: env.toast, Toaster: () => null }))

import { RunReportDialog } from './run-report-dialog'

function Location() {
  const location = useLocation()
  return <div data-testid="location" data-search={location.search} />
}

function rejectedRun(overrides: Partial<RunRecord> = {}): RunRecord {
  return {
    id: 'r_rejected',
    playbook_id: 'compose_up',
    playbook_name: '启动 Compose 项目',
    status: 'failed',
    dry_run: false,
    params: { project: 'myapp', file: '/var/lib/zaobot/compose/myapp/compose.yaml' },
    report: [
      {
        id: 'up',
        name: '启动项目',
        action: 'compose_up',
        status: 'failed',
        error:
          'compose 内容复检未通过：service `app` 不能使用 privileged。' +
          '请修改 /var/lib/zaobot/compose/myapp/compose.yaml（或 .env）后重试，' +
          '或用 compose_apply 重新部署；本次未执行 docker。',
      },
    ],
    ...overrides,
  }
}

function setup(run: RunRecord | null) {
  return render(
    <MemoryRouter initialEntries={['/containers']}>
      <RunReportDialog run={run} onClose={() => {}} />
      <Location />
    </MemoryRouter>,
  )
}

describe('RunReportDialog 的 compose 修复提示', () => {
  beforeEach(() => {
    env.toast.success.mockClear()
    env.toast.error.mockClear()
  })

  it('显示「需要手动修复…本次未执行 docker」与文件页链接', () => {
    setup(rejectedRun())
    const hint = screen.getByText(/需要手动修复/)
    expect(hint.textContent).toContain('本次未执行 docker')
    const link = screen.getByRole('link', { name: '去文件页修复' })
    expect(link).toHaveAttribute(
      'href',
      '/files?path=' + encodeURIComponent('/var/lib/zaobot/compose/myapp'),
    )
  })

  it('普通失败不显示修复提示', () => {
    setup(
      rejectedRun({
        report: [{ id: 'up', name: '启动项目', action: 'compose_up', status: 'failed', error: '路径不存在' }],
      }),
    )
    expect(screen.queryByText(/需要手动修复/)).toBeNull()
    expect(screen.queryByRole('link', { name: '去文件页修复' })).toBeNull()
  })

  it('app_start 拒绝显示提示但没有文件页链接', () => {
    setup(
      rejectedRun({
        playbook_id: 'app_start',
        params: { app: 'whoami', instance: 'redis-2' },
        report: [
          {
            id: 'start',
            name: '启动',
            action: 'app_start',
            status: 'failed',
            error: 'compose 内容复检未通过：service `app` 不能使用 privileged；本次未执行 docker。',
          },
        ],
      }),
    )
    expect(screen.getByText(/需要手动修复/)).toBeInTheDocument()
    expect(screen.queryByRole('link', { name: '去文件页修复' })).toBeNull()
  })
})