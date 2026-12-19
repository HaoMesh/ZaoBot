/* F-16 文件页纯函数测试：路径、格式、软链文案、编辑器换行、错误形状、上传 URL。 */

import { describe, expect, it } from 'vitest'
import { ApiError, type Api, type RequestOptions } from './api'
import {
  BATCH_DELETE_CONFIRM,
  LONG_FILE_OP,
  MAX_GUTTER_LINES,
  archiveFormatOf,
  basename,
  breadcrumbs,
  canOpenAsFile,
  chmodPath,
  compressPaths,
  conflictTextFile,
  copyPath,
  countLines,
  cursorLine,
  defaultArchiveName,
  deletePath,
  downloadUrl,
  editorTextFromFile,
  entryNameParts,
  eolLabel,
  extractArchive,
  fileErrorInfo,
  filterEntries,
  formatMode,
  formatMtime,
  formatSize,
  gutterText,
  hasPlaybook,
  invalidAbsolutePath,
  invalidEntryName,
  isArchive,
  isBinaryOrEncoding,
  isSpecialKind,
  isTooLarge,
  joinPath,
  kindLabel,
  linkTargetKind,
  mkdirPath,
  normalizePath,
  parentPath,
  renamePath,
  restoreBackup,
  serializeEditorText,
  uploadTarget,
  utf8Bytes,
  validMode,
  writeTextFile,
  type FileEntry,
} from './files'

function entry(patch: Partial<FileEntry> = {}): FileEntry {
  return {
    name: 'a.txt',
    kind: 'file',
    size: 5,
    mode: 0o644,
    uid: 0,
    gid: 0,
    mtime: 1_700_000_000,
    link_target: null,
    access: null,
    ...patch,
  }
}

describe('路径', () => {
  it('规范化补前导斜杠、折叠重复、去尾部', () => {
    expect(normalizePath(undefined)).toBe('/')
    expect(normalizePath('var/www/')).toBe('/var/www')
    expect(normalizePath('//var///www//')).toBe('/var/www')
    expect(normalizePath('/')).toBe('/')
  })

  it('上级、拼接与 basename', () => {
    expect(parentPath('/')).toBeNull()
    expect(parentPath('/var')).toBe('/')
    expect(parentPath('/var/www')).toBe('/var')
    expect(joinPath('/', 'etc')).toBe('/etc')
    expect(joinPath('/var/www', 'a.txt')).toBe('/var/www/a.txt')
    expect(basename('/var/www/a.txt')).toBe('a.txt')
    expect(basename('/')).toBe('/')
  })

  it('面包屑每段都有自己的绝对路径', () => {
    expect(breadcrumbs('/var/www')).toEqual([
      { label: '/', path: '/' },
      { label: 'var', path: '/var' },
      { label: 'www', path: '/var/www' },
    ])
    expect(breadcrumbs('/')).toEqual([{ label: '/', path: '/' }])
  })

  it('名字/路径/权限校验', () => {
    expect(invalidEntryName('')).toBeTruthy()
    expect(invalidEntryName('a/b')).toContain('/')
    expect(invalidEntryName('..')).toBeTruthy()
    expect(invalidEntryName('ok.txt')).toBeNull()
    expect(invalidAbsolutePath('relative')).toContain('绝对路径')
    expect(invalidAbsolutePath('/var/www')).toBeNull()
    expect(validMode('0644')).toBeNull()
    expect(validMode('0899')).toBeTruthy()
    expect(validMode('77777')).toBeTruthy()
  })
})

describe('列格式', () => {
  it('大小：目录 —，B 整数，其余 1024 进一位小数', () => {
    expect(formatSize(0, 'dir')).toBe('—')
    expect(formatSize(5)).toBe('5 B')
    expect(formatSize(1024)).toBe('1.0 KB')
    expect(formatSize(1536)).toBe('1.5 KB')
    expect(formatSize(1024 * 1024)).toBe('1.0 MB')
    expect(formatSize(3 * 1024 * 1024 * 1024)).toBe('3.0 GB')
  })

  it('权限 4 位八进制、所有者直接数字', () => {
    expect(formatMode(0o644)).toBe('0644')
    expect(formatMode(0o600)).toBe('0600')
    expect(formatMode(0o4755)).toBe('4755')
  })

  it('修改时间：今年 MM-DD HH:MM，跨年带年份', () => {
    const sameYear = new Date(2026, 10, 22, 10, 30).getTime() / 1000
    expect(formatMtime(sameYear, new Date(2026, 5, 1))).toBe('11-22 10:30')
    const old = new Date(2025, 0, 2, 3, 4).getTime() / 1000
    expect(formatMtime(old, new Date(2026, 5, 1))).toBe('2025-01-02 03:04')
  })

  it('名称文案：目录后缀、软链目标、断链与禁区', () => {
    expect(entryNameParts(entry({ kind: 'dir', name: 'etc' }))).toEqual({ base: 'etc', suffix: '/' })
    expect(entryNameParts(entry({ kind: 'symlink', name: 'link', link_target: '/etc/nginx', access: 'host_config' })))
      .toEqual({ base: 'link', suffix: '→ /etc/nginx', tone: 'muted' })
    expect(entryNameParts(entry({ kind: 'symlink', name: 'dead', link_target: '/nope', access: null })))
      .toEqual({ base: 'dead', suffix: '→ /nope（失效的链接）', tone: 'danger' })
    expect(entryNameParts(entry({ kind: 'symlink', name: 'k', link_target: '/data/master.key', access: 'forbidden' })))
      .toEqual({ base: 'k', suffix: '→ /data/master.key（受保护路径）', tone: 'danger' })
  })

  it('类型文字与特殊类型', () => {
    expect(kindLabel('dir')).toBe('目录')
    expect(kindLabel('pipe')).toBe('命名管道')
    expect(isSpecialKind('socket')).toBe(true)
    expect(isSpecialKind('file')).toBe(false)
  })

  it('link_kind 决定软链能否当文件打开；缺字段回退为可打开', () => {
    const link = (patch: Partial<FileEntry>) =>
      entry({ kind: 'symlink', link_target: '/srv/x', access: 'free', ...patch })
    expect(linkTargetKind(entry({ kind: 'dir', name: 'd' }))).toBe('dir')
    expect(linkTargetKind(link({ link_kind: 'dir' }))).toBe('dir')
    expect(canOpenAsFile(link({ link_kind: 'dir' }))).toBe(false)
    expect(canOpenAsFile(link({ link_kind: 'file' }))).toBe(true)
    expect(canOpenAsFile(link({ link_kind: 'pipe' }))).toBe(false)
    expect(canOpenAsFile(link({ link_kind: null }))).toBe(false)
    expect(canOpenAsFile(link({}))).toBe(true)
    expect(canOpenAsFile(entry())).toBe(true)
  })

  it('本地过滤不区分大小写，也匹配软链目标', () => {
    const rows = [
      entry({ name: 'A.txt' }),
      entry({ name: 'dir', kind: 'dir' }),
      entry({ name: 'ln', kind: 'symlink', link_target: '/opt/notes.log' }),
    ]
    expect(filterEntries(rows, '').length).toBe(3)
    expect(filterEntries(rows, 'a.t').map((row) => row.name)).toEqual(['A.txt'])
    expect(filterEntries(rows, 'opt').map((row) => row.name)).toEqual(['ln'])
    expect(filterEntries(rows, 'zzz')).toEqual([])
  })
})

describe('归档与下载', () => {
  it('归档格式识别', () => {
    expect(archiveFormatOf('a.tar.gz')).toBe('tar.gz')
    expect(archiveFormatOf('A.TGZ')).toBe('tar.gz')
    expect(archiveFormatOf('a.zip')).toBe('zip')
    expect(archiveFormatOf('a.tar')).toBe('tar')
    expect(archiveFormatOf('a.7z')).toBe('7z')
    expect(archiveFormatOf('a.gz')).toBe('gz')
    expect(archiveFormatOf('a.tar.zst')).toBe('tar.zst')
    expect(isArchive('a.tar')).toBe(true)
    expect(isArchive('a.tar.zst')).toBe(true)
    expect(isArchive('a.tar.old')).toBe(false)
    expect(isArchive('notes.txt')).toBe(false)
    expect(archiveFormatOf('a.tar.old')).toBeNull()
    expect(archiveFormatOf('notes.txt')).toBeNull()
  })

  it('压缩默认名随格式与数量变化', () => {
    expect(defaultArchiveName(['/tmp/site'], 'tar.gz')).toBe('site.tar.gz')
    expect(defaultArchiveName(['/tmp/a.zip'], 'zip')).toBe('a.zip')
    expect(defaultArchiveName(['/tmp/a', '/tmp/b'], 'zip')).toBe('archive.zip')
  })

  it('下载 URL 对中文与空格做 percent-encoding', () => {
    expect(downloadUrl('/var/www/中文 文件.txt')).toBe(
      '/api/files/download?path=' + encodeURIComponent('/var/www/中文 文件.txt'),
    )
    expect(uploadTarget('/var/www', 'a b.txt')).toBe('/var/www/a b.txt')
  })
})

describe('编辑器文本', () => {
  it('行数与光标行号', () => {
    expect(countLines('')).toBe(1)
    expect(countLines('a\nb\n')).toBe(3)
    expect(cursorLine('a\nb\nc', 2)).toBe(2)
    expect(cursorLine('a\nb\nc', 5)).toBe(3)
  })

  it('CRLF 进编辑器统一 LF，保存按原 eol 还原', () => {
    expect(editorTextFromFile('a\r\nb\r\n')).toBe('a\nb\n')
    expect(serializeEditorText('a\nb\n', 'crlf')).toBe('a\r\nb\r\n')
    expect(serializeEditorText('a\nb\n', 'lf')).toBe('a\nb\n')
    expect(serializeEditorText('a\nb\n', 'mixed')).toBe('a\nb\n')
  })

  it('EOL 标签与 UTF-8 字节数', () => {
    expect(eolLabel('lf')).toBe('LF')
    expect(eolLabel('crlf')).toBe('CRLF')
    expect(eolLabel('mixed')).toBe('混合')
    expect(utf8Bytes('中文')).toBe(6)
  })

  it('行号列截断到上限并标省略号', () => {
    const text = 'x\n'.repeat(MAX_GUTTER_LINES)
    const lines = gutterText(text).split('\n')
    expect(lines[0]).toBe('1')
    expect(lines[MAX_GUTTER_LINES - 1]).toBe(String(MAX_GUTTER_LINES))
    expect(lines[MAX_GUTTER_LINES]).toBe('…')
    expect(lines.length).toBe(MAX_GUTTER_LINES + 2)
  })
})

describe('错误与剧本存在性', () => {
  it('把 ApiError 拆成状态/文案/提示', () => {
    const error = new ApiError({ kind: 'http', status: 403, message: '该路径受面板保护', hint: '换个目录' })
    expect(fileErrorInfo(error)).toEqual({ status: 403, message: '该路径受面板保护', hint: '换个目录' })
    expect(fileErrorInfo(new Error('boom'))).toEqual({ message: 'boom' })
  })

  it('413 与二进制/编码错误识别', () => {
    expect(isTooLarge(new ApiError({ kind: 'http', status: 413, message: '内容过大' }))).toBe(true)
    expect(isBinaryOrEncoding(new ApiError({ kind: 'http', status: 400, message: '二进制文件，不能当文本编辑' }))).toBe(true)
    expect(isBinaryOrEncoding(new ApiError({ kind: 'http', status: 400, message: '不是 UTF-8（12 字节）' }))).toBe(true)
    expect(isBinaryOrEncoding(new ApiError({ kind: 'http', status: 403, message: '不是 UTF-8' }))).toBe(false)
  })

  it('409 的 current 只有形状完整才采用', () => {
    const current = { content: 'new', size: 3, mtime: 10, rev: 'a'.repeat(64), mode: 0o644, bom: false, eol: 'lf', access: 'free' }
    const error = new ApiError({
      kind: 'http',
      status: 409,
      message: '文件已被改过',
      body: { error: '文件已被改过', current },
    })
    expect(conflictTextFile(error)?.content).toBe('new')
    const broken = new ApiError({ kind: 'http', status: 409, message: 'x', body: { current: { content: 1 } } })
    expect(conflictTextFile(broken)).toBeNull()
  })

  it('批量删除确认词是「删除」；剧本存在性按 id 判断', () => {
    expect(BATCH_DELETE_CONFIRM).toBe('删除')
    expect(hasPlaybook({ items: [{ id: 'nginx_test', name: 'nginx', params: [] }] }, 'nginx_test')).toBe(true)
    expect(hasPlaybook({ items: [] }, 'nginx_test')).toBe(false)
    expect(hasPlaybook(undefined, 'nginx_test')).toBe(false)
  })
})

/* ---------------- 长操作请求选项 ---------------- */

interface RecordedCall {
  path: string
  body?: unknown
  options?: RequestOptions
}

/** 记录每次写请求的 path/body/options；不需要真实网络。 */
function recordingApi(): { api: Api; calls: RecordedCall[] } {
  const calls: RecordedCall[] = []
  const record = (path: string, body?: unknown, options?: RequestOptions): Promise<unknown> => {
    calls.push({ path, body, options })
    return Promise.resolve({})
  }
  return { api: { post: record, put: record, del: record } as unknown as Api, calls }
}

describe('长操作请求选项', () => {
  it('删除/复制/压缩/解压/恢复都带 timeoutMs: 0，不设客户端上限', async () => {
    expect(LONG_FILE_OP).toEqual({ timeoutMs: 0 })
    const { api, calls } = recordingApi()
    await deletePath(api, '/var/www/site', 'site')
    await copyPath(api, '/var/www/a', '/var/www/b', false)
    await compressPaths(api, ['/var/www/a'], '/var/www/a.tar.gz', 'tar.gz')
    await extractArchive(api, '/var/www/a.tar.gz', '/var/www', false)
    await restoreBackup(api, '/var/www/a.txt', 'a.txt-20261127-101500-0001')

    expect(calls.map((call) => [call.path, call.options])).toEqual([
      ['/files', { timeoutMs: 0 }],
      ['/files/copy', { timeoutMs: 0 }],
      ['/files/compress', { timeoutMs: 0 }],
      ['/files/extract', { timeoutMs: 0 }],
      ['/files/restore', { timeoutMs: 0 }],
    ])
  })

  it('再认证重试：headers 与 timeoutMs: 0 同时保留', async () => {
    const { api, calls } = recordingApi()
    const headers = { 'x-zaobot-reauth': 'tok-abc-999' }
    await deletePath(api, '/var/www/site', 'site', { headers })
    await copyPath(api, '/var/www/a', '/var/www/b', false, { headers })
    await compressPaths(api, ['/var/www/a'], '/var/www/a.tar.gz', 'tar.gz', { headers })
    await extractArchive(api, '/var/www/a.tar.gz', '/var/www', false, { headers })
    await restoreBackup(api, '/var/www/a.txt', 'a.txt-20261127-101500-0001', { headers })

    expect(calls.map((call) => call.options)).toEqual(
      calls.map(() => ({ headers, timeoutMs: 0 })),
    )
  })

  it('mkdir/rename/chmod/write 不传请求选项，保持 Api 默认 30s', async () => {
    const { api, calls } = recordingApi()
    await mkdirPath(api, '/var/www/logs')
    await renamePath(api, '/var/www/a', '/var/www/b')
    await chmodPath(api, '/var/www/a', '0644')
    await writeTextFile(api, '/var/www/a', 'x', null)

    expect(calls.map((call) => call.path)).toEqual([
      '/files/mkdir',
      '/files/rename',
      '/files/chmod',
      '/files/write',
    ])
    for (const call of calls) expect(call.options).toBeUndefined()
  })
})
