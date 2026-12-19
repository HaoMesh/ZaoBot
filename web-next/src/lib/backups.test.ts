import { describe, expect, it, vi } from 'vitest'
import type { Api } from './api'
import {
  backupSizeText,
  backupTimeText,
  deletePanelBackup,
  isBackupFile,
  latestBackupHint,
  normalizeBackupInspection,
  normalizeBackupItems,
  normalizeZaobotBackupList,
  requestBackupDownload,
  restoreCommands,
  startBackupDownload,
  verifyPanelBackup,
} from './backups'

const FILE = 'zaobot-backup-20261129-120000-abcd1234-0.zaobotbackup'

function fakeApi() {
  const post = vi.fn()
  const del = vi.fn()
  return { api: { post, del } as unknown as Api, post, del }
}

describe('备份数据层', () => {
  it('只接受后端生成的文件名，异常条目被丢弃', () => {
    expect(isBackupFile(FILE)).toBe(true)
    expect(isBackupFile('notes.txt')).toBe(false)
    expect(isBackupFile('zaobot-backup-x.zaobotbackup/../x')).toBe(false)
    expect(normalizeBackupItems([
      { file: FILE, bytes: 1024, modified_at: 100 },
      { file: '/etc/passwd', bytes: 1 },
      { file: 'zaobot-backup-a.zaobotbackup', bytes: '2048', modified_at: '50' },
      null,
    ])).toEqual([
      { file: FILE, bytes: 1024, modified_at: 100 },
      { file: 'zaobot-backup-a.zaobotbackup', bytes: 2048, modified_at: 50 },
    ])
  })

  it('清单归一缺失字段，大小与时间可读', () => {
    expect(normalizeZaobotBackupList(null)).toEqual({
      dir: '',
      data_dir: '',
      items: [],
      truncated: false,
      warning: '',
    })
    expect(backupSizeText(0)).toBe('0 B')
    expect(backupSizeText(1536)).toBe('1.5 KB')
    expect(backupSizeText(20 * 1024 * 1024)).toBe('20 MB')
    expect(backupTimeText(0)).toBe('—')
    expect(backupTimeText(1700000000)).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/)
  })

  it('最近备份提示：空、今天、N 天前', () => {
    expect(latestBackupHint([], 1_800_000_000_000)).toContain('还没有')
    const now = 1_800_000_000
    expect(latestBackupHint([
      { file: FILE, bytes: 1, modified_at: now - 60 },
    ], now * 1000)).toContain('今天')
    expect(latestBackupHint([
      { file: FILE, bytes: 1, modified_at: now - 3 * 86400 },
    ], now * 1000)).toContain('3 天前')
  })

  it('校验结果归一 counts；缺字段不渲染 undefined', () => {
    const result = normalizeBackupInspection({
      file: FILE,
      schema_version: 17,
      counts: [{ name: 'zaobot.db', count: 1 }, { name: '', count: 3 }, null],
    })
    expect(result.schema_version).toBe(17)
    expect(result.counts).toEqual([{ name: 'zaobot.db', count: 1 }])
    expect(result.total_files).toBe(0)
    expect(result.hostname).toBe('')
  })

  it('恢复命令只含停机 CLI，不做 Web 恢复', () => {
    const commands = restoreCommands('/var/lib/zaobot', '/var/lib/zaobot-backups', FILE)
    expect(commands).toEqual([
      'sudo systemctl stop zaobot',
      "sudo /usr/local/bin/zaobot restore '/var/lib/zaobot-backups/" + FILE + "' --data-dir '/var/lib/zaobot'",
      'sudo systemctl start zaobot',
    ])
    expect(commands.join('\n')).not.toMatch(/\/api\//)
    const quoted = restoreCommands("/srv/pa'nel", '/srv/backups', FILE)[1]
    expect(quoted).toContain("'/srv/pa'\\''nel'")
  })

  it('下载先换一次性票据，非法 URL 拒绝', async () => {
    const first = fakeApi()
    first.post.mockResolvedValueOnce({ url: '/api/backups/' + FILE + '/download?ticket=abc', expires_in: 60 })
    await expect(requestBackupDownload(first.api, FILE, 'pw')).resolves.toEqual({
      url: '/api/backups/' + FILE + '/download?ticket=abc',
      expires_in: 60,
    })
    expect(first.post).toHaveBeenCalledWith(
      '/backups/' + FILE + '/download',
      { password: 'pw' },
    )

    const second = fakeApi()
    second.post.mockResolvedValueOnce({ url: 'https://evil.example/x' })
    await expect(requestBackupDownload(second.api, FILE, 'pw')).rejects.toThrow('下载地址无效')
  })

  it('下载用同源隐藏 iframe，不写 window.location', () => {
    const before = window.location.href
    const url = '/api/backups/' + FILE + '/download?ticket=abc'
    startBackupDownload(url)
    const frame = document.querySelector<HTMLIFrameElement>(
      'iframe[data-role="backup-download"]',
    )
    expect(frame).not.toBeNull()
    expect(frame?.hidden).toBe(true)
    expect(frame?.getAttribute('src')).toBe(url)
    // 不再整页跳转：location 原样不动，失败时不会把 SPA 顶成 JSON 错误页。
    expect(window.location.href).toBe(before)
    frame?.remove()
  })

  it('校验与删除请求形状固定，文件先 URL 编码', async () => {
    const { api, post, del } = fakeApi()
    post.mockResolvedValueOnce({ file: FILE, schema_version: 3, counts: [] })
    await verifyPanelBackup(api, FILE, 'passphrase-123', 'current-pw')
    expect(post).toHaveBeenCalledWith(
      '/backups/' + FILE + '/verify',
      { passphrase: 'passphrase-123', password: 'current-pw' },
      { timeoutMs: 0 },
    )

    del.mockResolvedValueOnce({ deleted: FILE })
    await deletePanelBackup(api, FILE, 'pw')
    expect(del).toHaveBeenCalledWith('/backups/' + FILE, {
      password: 'pw',
      confirm: FILE,
    })
  })
})
