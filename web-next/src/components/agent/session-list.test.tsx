/* 会话列表：标题搜索（大小写不敏感）、无匹配提示与清除、Escape 清空，
 * 以及原有新建/刷新/选择/删除回调不受影响。 */

import { cleanup, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { ComponentProps } from 'react'
import type { AgentSession, AgentSessions } from '@/lib/agent/store'
import { SessionList } from './session-list'

const NOW = (() => {
  const today = new Date()
  today.setHours(12, 0, 0, 0)
  return Math.floor(today.getTime() / 1000)
})()
const YESTERDAY = (() => {
  const day = new Date(NOW * 1000)
  day.setDate(day.getDate() - 1)
  return Math.floor(day.getTime() / 1000)
})()

const ITEMS: AgentSession[] = [
  { id: 's_deploy', title: 'Deploy nginx', message_count: 2, updated_at: NOW },
  { id: 's_backup', title: '数据库备份', message_count: 1, updated_at: NOW - 3600 },
  { id: 's_rollback', title: 'deploy rollback', message_count: 3, updated_at: YESTERDAY },
  { id: 's_patrol', title: '夜间巡检', message_count: 1, updated_at: YESTERDAY - 3600 },
]

function sessionsOf(items: AgentSession[], status: AgentSessions['status'] = 'ready', error: string | null = null): AgentSessions {
  return { status, items, error }
}

type Props = ComponentProps<typeof SessionList>

function makeProps(overrides: Partial<Props> = {}): Props {
  return {
    sessions: sessionsOf(ITEMS),
    activeId: null,
    onSelect: vi.fn(),
    onDelete: vi.fn(),
    onRefresh: vi.fn(),
    onCreate: vi.fn(),
    ...overrides,
  }
}

function renderList(overrides: Partial<Props> = {}) {
  const props = makeProps(overrides)
  render(<SessionList {...props} />)
  return props
}

function searchInput() {
  return screen.getByRole('textbox', { name: '搜索会话' })
}

afterEach(() => {
  cleanup()
})

describe('会话搜索', () => {
  it('按标题大小写不敏感过滤，过滤后仍按今天/昨天分组', async () => {
    const user = userEvent.setup()
    const props = renderList({ activeId: 's_deploy' })

    expect(searchInput()).toHaveAttribute('placeholder', '搜索会话')
    expect(screen.getByText('Deploy nginx')).toBeInTheDocument()
    expect(screen.getByText('数据库备份')).toBeInTheDocument()
    expect(screen.getByText('今天')).toBeInTheDocument()
    expect(screen.getByText('昨天')).toBeInTheDocument()

    await user.type(searchInput(), 'DEPLOY')

    expect(screen.getByText('Deploy nginx')).toBeInTheDocument()
    expect(screen.getByText('deploy rollback')).toBeInTheDocument()
    expect(screen.queryByText('数据库备份')).not.toBeInTheDocument()
    expect(screen.queryByText('夜间巡检')).not.toBeInTheDocument()
    expect(screen.getByText('今天')).toBeInTheDocument()
    expect(screen.getByText('昨天')).toBeInTheDocument()
    expect(screen.queryByText('更早')).not.toBeInTheDocument()

    // 搜索不清空选中会话，也不触发选择回调。
    expect(props.onSelect).not.toHaveBeenCalled()
    expect(document.querySelector('li.agent-session.is-active')?.getAttribute('data-session-id')).toBe('s_deploy')
  })

  it('无匹配时显示提示；右侧清除按钮与提示里的按钮都能恢复列表', async () => {
    const user = userEvent.setup()
    renderList()

    await user.type(searchInput(), 'zzz')

    expect(screen.getByText('没有匹配的会话')).toBeInTheDocument()
    expect(screen.queryByText('Deploy nginx')).not.toBeInTheDocument()
    expect(screen.queryByText('今天')).not.toBeInTheDocument()

    const status = screen.getByRole('status')
    const clearButtons = screen.getAllByRole('button', { name: '清除搜索' })
    expect(clearButtons).toHaveLength(2)
    expect(within(status).getByRole('button', { name: '清除搜索' })).toBeInTheDocument()

    // 搜索框右侧的图标按钮先于提示行出现。
    await user.click(clearButtons[0])
    expect(searchInput()).toHaveValue('')
    expect(screen.queryByText('没有匹配的会话')).not.toBeInTheDocument()
    expect(screen.getByText('Deploy nginx')).toBeInTheDocument()

    await user.type(searchInput(), 'zzz')
    await user.click(within(screen.getByRole('status')).getByRole('button', { name: '清除搜索' }))
    expect(searchInput()).toHaveValue('')
    expect(screen.queryByText('没有匹配的会话')).not.toBeInTheDocument()
    expect(screen.getByText('数据库备份')).toBeInTheDocument()
  })

  it('按 Escape 清空搜索并恢复完整列表', async () => {
    const user = userEvent.setup()
    renderList()

    await user.type(searchInput(), '数据库')
    expect(screen.queryByText('Deploy nginx')).not.toBeInTheDocument()

    await user.keyboard('{Escape}')
    expect(searchInput()).toHaveValue('')
    expect(screen.getByText('Deploy nginx')).toBeInTheDocument()
    expect(screen.getByText('数据库备份')).toBeInTheDocument()
  })

  it('新建、刷新、选择与删除回调保持原有契约', async () => {
    const user = userEvent.setup()
    const props = renderList()

    await user.click(screen.getByRole('button', { name: '新建对话' }))
    expect(props.onCreate).toHaveBeenCalledTimes(1)

    await user.click(screen.getByRole('button', { name: '刷新会话列表' }))
    expect(props.onRefresh).toHaveBeenCalledTimes(1)

    await user.click(screen.getByText('Deploy nginx'))
    expect(props.onSelect).toHaveBeenCalledWith('s_deploy')

    await user.click(screen.getByRole('button', { name: '删除会话 Deploy nginx' }))
    expect(props.onDelete).toHaveBeenCalledWith(ITEMS[0])
  })

  it('空列表仍显示原空状态，搜索不会改成无匹配提示', async () => {
    const user = userEvent.setup()
    renderList({ sessions: sessionsOf([]) })

    expect(screen.getByText('还没有会话')).toBeInTheDocument()
    expect(searchInput()).toBeInTheDocument()

    await user.type(searchInput(), 'zzz')
    expect(screen.getByText('还没有会话')).toBeInTheDocument()
    expect(screen.queryByText('没有匹配的会话')).not.toBeInTheDocument()
    expect(screen.getByRole('button', { name: '清除搜索' })).toBeInTheDocument()
  })

  it('加载中与失败时保留原提示，不出现无匹配提示', async () => {
    const user = userEvent.setup()
    const props = makeProps({ sessions: sessionsOf([], 'loading') })
    const { rerender } = render(<SessionList {...props} />)

    expect(screen.getByLabelText('正在加载会话')).toBeInTheDocument()
    await user.type(searchInput(), 'zzz')
    expect(screen.getByLabelText('正在加载会话')).toBeInTheDocument()
    expect(screen.queryByText('没有匹配的会话')).not.toBeInTheDocument()

    rerender(<SessionList {...props} sessions={sessionsOf([], 'error', '会话库炸了')} />)
    expect(screen.getByText('会话列表加载失败')).toBeInTheDocument()
    expect(screen.getByText('会话库炸了')).toBeInTheDocument()
    expect(screen.queryByText('没有匹配的会话')).not.toBeInTheDocument()
  })
})
