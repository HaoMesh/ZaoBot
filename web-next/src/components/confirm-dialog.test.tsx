/* useConfirmText：确认门把用户键入的文本交回调用方（服务端 confirm 校验用）。
 * 取消返回 false；确认返回键入的字符串；没有 requireText 时返回空串。
 * 既有 useConfirm（Promise<boolean>）行为不变。 */

import { useState } from 'react'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it } from 'vitest'
import { useConfirm, useConfirmText, type ConfirmOptions } from './confirm-dialog'

/** 把 hook 的结果挂到按钮上，测试直接驱动。 */
function TextHarness({ options, onResult }: { options: ConfirmOptions; onResult: (v: string | false) => void }) {
  const { confirmText, dialog } = useConfirmText()
  const [busy, setBusy] = useState(false)
  return (
    <div>
      <button
        type="button"
        disabled={busy}
        onClick={async () => {
          setBusy(true)
          const value = await confirmText(options)
          onResult(value)
          setBusy(false)
        }}
      >
        打开确认
      </button>
      {dialog}
    </div>
  )
}

function BoolHarness({ options, onResult }: { options: ConfirmOptions; onResult: (v: boolean) => void }) {
  const { confirm, dialog } = useConfirm()
  return (
    <div>
      <button type="button" onClick={async () => onResult(await confirm(options))}>
        打开确认
      </button>
      {dialog}
    </div>
  )
}

describe('useConfirmText', () => {
  it('键入文本确认时原样返回', async () => {
    const results: Array<string | false> = []
    render(<TextHarness options={{ title: '删除容器 web-1', requireText: 'web-1' }} onResult={(v) => results.push(v)} />)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '打开确认' }))
    await screen.findByRole('dialog')
    await user.type(screen.getByLabelText('输入确认'), 'web-1')
    await user.click(screen.getByRole('button', { name: '确认' }))
    await waitFor(() => expect(results).toEqual(['web-1']))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  })

  it('取消返回 false，不返回文本', async () => {
    const results: Array<string | false> = []
    render(<TextHarness options={{ title: '删除容器 web-1', requireText: 'web-1' }} onResult={(v) => results.push(v)} />)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '打开确认' }))
    await screen.findByRole('dialog')
    await user.type(screen.getByLabelText('输入确认'), 'web-1')
    await user.click(screen.getByRole('button', { name: '取消' }))
    await waitFor(() => expect(results).toEqual([false]))
  })

  it('没有 requireText 时确认返回空串', async () => {
    const results: Array<string | false> = []
    render(<TextHarness options={{ title: '删除网络' }} onResult={(v) => results.push(v)} />)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '打开确认' }))
    await screen.findByRole('dialog')
    expect(screen.queryByLabelText('输入确认')).toBeNull()
    await user.click(screen.getByRole('button', { name: '确认' }))
    await waitFor(() => expect(results).toEqual(['']))
  })

  it('既有 useConfirm 仍返回布尔值', async () => {
    const results: boolean[] = []
    render(<BoolHarness options={{ title: '普通确认' }} onResult={(v) => results.push(v)} />)
    const user = userEvent.setup()
    await user.click(screen.getByRole('button', { name: '打开确认' }))
    await screen.findByRole('dialog')
    await user.click(screen.getByRole('button', { name: '确认' }))
    await waitFor(() => expect(results).toEqual([true]))
  })
})
