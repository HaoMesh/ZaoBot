/* C29-02 系统更新卡：不可检查、需重启、安全更新、stale 列表与响应式结构。
 * 卡片只消费假的 query 对象，不发真实请求。 */

import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'
import type { SystemUpdateItem, SystemUpdates, SystemUpdatesQuery } from '@/lib/system-updates'
import { UpdatesCard } from './updates-card'

function data(overrides: Partial<SystemUpdates> = {}): SystemUpdates {
  return {
    available: true,
    checked_at: 1765000000,
    container: false,
    reboot: { required: false, packages: [], note: '未检测到重启标记' },
    lists: { updated_at: 1764900000, age_secs: 3600, stale: false, empty: false },
    packages: {
      upgradable: 0,
      security: 0,
      security_known: true,
      new_installs: 0,
      removals: 0,
      kept_back: [],
      phased: [],
      items: [],
      items_truncated: false,
    },
    ...overrides,
  }
}

function fakeQuery(
  value: SystemUpdates,
  overrides: Record<string, unknown> = {},
): SystemUpdatesQuery {
  return {
    data: value,
    isPending: false,
    isError: false,
    error: null,
    refetch: vi.fn(async () => undefined),
    refresh: vi.fn(),
    ...overrides,
  } as unknown as SystemUpdatesQuery
}

function card(): HTMLElement {
  const title = screen.getByText('系统更新')
  const element = title.closest('[data-slot="card"]')
  if (!(element instanceof HTMLElement)) throw new Error('系统更新卡不存在')
  return element
}

const ITEMS: SystemUpdateItem[] = [
  { name: 'liblzma5', from: '5.8.1-1', to: '5.8.1-2', security: true, phased: false },
  { name: 'openssl', from: '3.0.1', to: '3.0.2', security: true, phased: false },
  { name: 'chrome', from: '130.0', to: '131.0', security: false, phased: true },
  { name: 'curl', from: '8.5', to: '8.6', security: false, phased: false },
  { name: 'tzdata', from: '2025a', to: '2025b', security: false, phased: false },
  { name: 'vim', from: '9.0', to: '9.1', security: false, phased: false },
  { name: 'wget', from: '1.21', to: '1.22', security: false, phased: false },
]

describe('系统更新卡：不可检查', () => {
  it('显示 note 与检查时间，不渲染计数、不出现升级/重启按钮', () => {
    const note = '当前运行在容器内，容器状态不能代表宿主系统'
    render(
      <UpdatesCard
        query={fakeQuery(
          data({
            available: false,
            note,
            container: true,
            reboot: null,
            lists: null,
            packages: null,
          }),
        )}
      />,
    )

    expect(screen.getByText('无法检查系统更新')).toBeInTheDocument()
    expect(screen.getByText(note)).toBeInTheDocument()
    expect(screen.getByText(/检查时间：/)).toBeInTheDocument()
    expect(screen.queryByTestId('updates-counts')).not.toBeInTheDocument()
    expect(screen.queryByTestId('updates-packages')).not.toBeInTheDocument()

    const withinCard = within(card())
    expect(
      withinCard.queryByRole('button', { name: /安装更新|一键升级|重启/ }),
    ).toBeNull()
    expect(withinCard.getByRole('button', { name: '重新检查' })).toBeInTheDocument()
    expect(withinCard.getByText(/只读检查：面板不会执行 apt update/)).toBeInTheDocument()
  })
})

describe('系统更新卡：需重启 + 安全更新 + 包列表', () => {
  it('渲染计数、重启 Alert、安全/暂缓徽标、截断提示与 phased/kept back', () => {
    render(
      <UpdatesCard
        query={fakeQuery(
          data({
            reboot: {
              required: true,
              packages: [
                'linux-image-amd64',
                'linux-headers-amd64',
                'linux-libc-dev',
                'libc6',
                'systemd',
                'udev',
                'initramfs-tools',
                'grub-common',
              ],
              note: '内核已更新',
            },
            packages: {
              upgradable: 97,
              security: 94,
              security_known: true,
              new_installs: 1,
              removals: 2,
              kept_back: ['tzdata'],
              phased: ['google-chrome-stable'],
              items: ITEMS,
              items_truncated: true,
            },
          }),
        )}
      />,
    )

    expect(screen.getAllByText('系统需要重启').length).toBeGreaterThanOrEqual(2)
    expect(card().querySelector('[data-tone="danger"]')).not.toBeNull()

    const counts = screen.getByTestId('updates-counts')
    expect(within(counts).getByText('97')).toBeInTheDocument()
    expect(within(counts).getByText('94')).toBeInTheDocument()
    expect(within(counts).getByText('1')).toBeInTheDocument()
    expect(within(counts).getByText('2')).toBeInTheDocument()

    const reboot = screen.getByTestId('updates-reboot')
    expect(within(reboot).getByText('系统需要重启')).toBeInTheDocument()
    expect(within(reboot).getByText(/等 2 个包/)).toBeInTheDocument()
    expect(within(reboot).getByText('内核已更新')).toBeInTheDocument()

    const list = screen.getByTestId('updates-packages')
    expect(within(list).getAllByRole('listitem')).toHaveLength(6)
    expect(within(list).getByText('liblzma5')).toHaveClass('mono')
    expect(within(list).getByText('5.8.1-1 → 5.8.1-2')).toBeInTheDocument()
    expect(within(list).getAllByText('安全')).toHaveLength(2)
    expect(within(list).getByText('暂缓')).toBeInTheDocument()
    expect(within(list).queryByText('wget')).not.toBeInTheDocument()

    expect(screen.getByText('还有 92 个')).toBeInTheDocument()
    expect(screen.getByText(/暂缓升级（phased）：google-chrome-stable/)).toBeInTheDocument()
    expect(screen.getByText(/保持不升级（kept back）：tzdata/)).toBeInTheDocument()
    expect(
      screen.getByText('只读检查：面板不会执行 apt update / upgrade，也不会重启系统。'),
    ).toBeInTheDocument()

    expect(screen.queryByRole('button', { name: /安装更新|一键升级|重启/ })).toBeNull()
  })

  it('security_known=false 时安全更新显示「不可用」，不猜 0', () => {
    render(
      <UpdatesCard
        query={fakeQuery(
          data({
            packages: {
              upgradable: 5,
              security: 0,
              security_known: false,
              new_installs: 0,
              removals: 0,
              kept_back: [],
              phased: [],
              items: [],
              items_truncated: false,
            },
          }),
        )}
      />,
    )
    const security = screen.getByTestId('updates-count-security')
    expect(within(security).getByText('不可用')).toBeInTheDocument()
    expect(within(security).queryByText('0')).not.toBeInTheDocument()
  })
})

describe('系统更新卡：列表陈旧', () => {
  it('显示 warning 与上次列表更新时间，不显示「已是最新」', () => {
    render(
      <UpdatesCard
        query={fakeQuery(
          data({
            lists: { updated_at: null, age_secs: 300000, stale: true, empty: false },
          }),
        )}
      />,
    )

    expect(screen.queryByText('已是最新')).not.toBeInTheDocument()
    expect(screen.getByText('列表可能不完整，无法确认')).toBeInTheDocument()
    expect(card().querySelector('[data-tone="warn"]')).not.toBeNull()

    const warning = screen.getByTestId('updates-stale-lists')
    expect(
      within(warning).getByText(
        'apt 列表可能不完整，面板不会自动 apt update；请先在终端刷新列表。',
      ),
    ).toBeInTheDocument()
    expect(within(warning).getByText('上次列表更新：—')).toBeInTheDocument()
  })

  it('RHEL / dnf 模式下展示 DNF 标识与 dnf makecache 文案', () => {
    render(
      <UpdatesCard
        query={fakeQuery(
          data({
            manager: 'dnf',
            lists: { updated_at: null, age_secs: 300000, stale: true, empty: true },
          }),
        )}
      />,
    )
    expect(screen.getByText('dnf')).toBeInTheDocument()
    expect(
      screen.getByText('dnf 本地缓存可能不完整，面板不会自动 dnf makecache；请先在终端刷新缓存。'),
    ).toBeInTheDocument()
    expect(
      screen.getByText('只读检查：面板不会执行 dnf makecache / upgrade，也不会重启系统。'),
    ).toBeInTheDocument()
  })
})

describe('系统更新卡：动作与响应式', () => {
  it('「重新检查」调用 query.refresh，卡片内只有这一个按钮', async () => {
    const refresh = vi.fn()
    const user = userEvent.setup()
    render(<UpdatesCard query={fakeQuery(data(), { refresh })} />)

    const withinCard = within(card())
    expect(withinCard.getAllByRole('button')).toHaveLength(1)
    await user.click(withinCard.getByRole('button', { name: '重新检查' }))
    expect(refresh).toHaveBeenCalledTimes(1)
  })

  it('390 结构：卡片与行可收缩，计数两列（sm 起四列），长文本可换行', () => {
    render(<UpdatesCard query={fakeQuery(data({ packages: { ...data().packages!, items: ITEMS, upgradable: 7 } }))} />)

    expect(card().className).toContain('min-w-0')
    expect(screen.getByTestId('system-updates').className).toContain('min-w-0')

    const counts = screen.getByTestId('updates-counts')
    expect(counts.className).toContain('grid-cols-2')
    expect(counts.className).toContain('sm:grid-cols-4')
    for (const cell of Array.from(counts.children)) {
      expect((cell as HTMLElement).className).toContain('min-w-0')
    }

    for (const row of within(screen.getByTestId('updates-packages')).getAllByRole('listitem')) {
      expect(row.className).toContain('min-w-0')
      expect(row.className).toContain('flex-wrap')
    }
    expect(screen.getByText('liblzma5').className).toContain('break-all')
  })
})
