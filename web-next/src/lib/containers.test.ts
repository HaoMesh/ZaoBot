/* 容器页数据层与执行服务的纯函数测试（对照 v1 web-tests/page-containers-store.test.js）。 */

import { describe, expect, it } from 'vitest'
import {
  composeBackendNameTakenError,
  composeDeployParams,
  composeExternal,
  composeFile,
  composeFileMissing,
  composeFileSymlink,
  composeMultipleConfigFiles,
  composeNameTaken,
  composeOperable,
  composeProjectError,
  composeState,
  containerDeleteRoute,
  containerState,
  containerSummary,
  containerVerbs,
  countImages,
  dfEntries,
  envContentError,
  errorText,
  filterByName,
  filterByProject,
  imageCleanable,
  imageLabel,
  imageMatchesFilter,
  imageNoteError,
  imageNoteLength,
  imageRefOf,
  imageUsedCount,
  isDaemonError,
  isImageRef,
  listCount,
  logLineCount,
  normalizeTab,
  portsText,
  proxyEligible,
  proxyOffReason,
  proxyTargetOf,
  publishedPorts,
  scrollLogOnce,
  shortId,
  sitesForContainer,
  statsItems,
  volumeSections,
  type ComposeProject,
  type ContainerItem,
  type ImageItem,
} from './containers'
import { failureText, normalizeParams } from './runs'
import type { Api } from './api'

const LIST: ContainerItem[] = [
  { name: 'web-nginx-1', image: 'nginx:1.25', state: 'running', compose_project: 'shop', ports: '0.0.0.0:8080->80/tcp' },
  { name: 'db-1', image: 'postgres:16', state: 'exited', compose_project: null, ports: '' },
  { name: 'cache-1', image: 'redis:7', state: 'paused' },
]

const COMPOSE: ComposeProject[] = [
  { name: 'shop', services: ['web', 'db'], container_count: 2, running_count: 1, working_dir: '/var/lib/zaobot/compose/shop', file: '/var/lib/zaobot/compose/shop/compose.yaml', managed: true },
  { name: 'ext', services: ['db'], container_count: 1, running_count: 1, working_dir: '/srv/ext', file: '/srv/ext/compose.yaml', managed: false },
  { name: 'ghostproj', services: ['worker'], container_count: 1, running_count: 0, working_dir: null, file: null, managed: false },
  { name: 'multi', services: ['a', 'b'], container_count: 2, running_count: 1, working_dir: '/srv/multi', file: null, managed: false, multiple_config_files: true },
]

describe('容器页纯函数', () => {
  it('分段：非法值回总览，九个合法值原样', () => {
    expect(normalizeTab(undefined)).toBe('overview')
    expect(normalizeTab('bogus')).toBe('overview')
    expect(normalizeTab('images')).toBe('overview')
    expect(normalizeTab('images-remote')).toBe('overview')
    for (const value of [
      'overview', 'containers', 'apps', 'images-local', 'compose',
      'networks', 'volumes', 'registries', 'settings',
    ] as const) {
      expect(normalizeTab(value)).toBe(value)
    }
  })

  it('计数：data 没加载过返回 undefined', () => {
    expect(listCount(undefined)).toBeUndefined()
    expect(listCount(null)).toBeUndefined()
    expect(listCount({})).toBeUndefined()
    expect(listCount({ items: [] })).toBe(0)
    expect(listCount({ items: [1, 2] })).toBe(2)
  })

  it('容器状态：六种状态各自的灯与文案，其它原样显示字符串', () => {
    expect(containerState('running')).toEqual({ lamp: 'ok', label: '运行中' })
    expect(containerState('exited')).toEqual({ lamp: 'muted', label: '已停止' })
    expect(containerState('paused')).toEqual({ lamp: 'warn', label: '已暂停' })
    expect(containerState('restarting')).toEqual({ lamp: 'warn', label: '重启中' })
    expect(containerState('dead')).toEqual({ lamp: 'danger', label: '已死亡' })
    expect(containerState('created')).toEqual({ lamp: 'muted', label: '已创建' })
    expect(containerState('mystery')).toEqual({ lamp: 'unknown', label: 'mystery' })
    expect(containerState(null)).toEqual({ lamp: 'unknown', label: '未知' })
  })

  it('菜单启用：运行中才有停止/暂停，已停止才有启动，重启总是有', () => {
    expect(containerVerbs('running')).toEqual({ start: false, stop: true, restart: true, pause: true, unpause: false })
    expect(containerVerbs('exited')).toEqual({ start: true, stop: false, restart: true, pause: false, unpause: false })
    expect(containerVerbs('paused')).toEqual({ start: false, stop: false, restart: true, pause: false, unpause: true })
    expect(containerVerbs('restarting').restart).toBe(true)
    expect(containerVerbs('dead').restart).toBe(true)
  })

  it('删除分路：exited / created / dead 直接删，其余状态先停再删', () => {
    for (const state of ['exited', 'created', 'dead']) expect(containerDeleteRoute(state)).toBe('remove')
    for (const state of ['running', 'paused', 'restarting', '', null, undefined, 'removing']) {
      expect(containerDeleteRoute(state)).toBe('stop_remove')
    }
  })

  it('ID 截断：sha256 前缀不占 12 位', () => {
    expect(shortId('sha256:0123456789abcdef0123456789abcdef')).toBe('0123456789ab')
    expect(shortId('a1b2c3d4e5f60718')).toBe('a1b2c3d4e5f6')
    expect(shortId('abc')).toBe('abc')
    expect(shortId(null)).toBe('')
  })

  it('镜像引用：仓库+标签；<none> 丢弃；无仓库退回短 ID', () => {
    expect(imageRefOf({ repository: 'nginx', tag: '1.25', id: 'sha256:x' })).toBe('nginx:1.25')
    expect(imageRefOf({ repository: 'nginx', tag: '<none>', id: 'sha256:x' })).toBe('nginx')
    expect(imageRefOf({ repository: '', tag: '<none>', id: 'sha256:0123456789ab' })).toBe('0123456789ab')
    expect(imageRefOf(null)).toBe('')
  })

  it('镜像标签：（无标签）规则', () => {
    expect(imageLabel({ repository: 'nginx', tag: '1.25' })).toBe('nginx:1.25')
    expect(imageLabel({ repository: '', tag: '<none>' })).toBe('（无标签）')
    expect(imageLabel({ repository: '<none>', tag: '1.25' })).toBe('（无标签）')
    expect(imageLabel({ repository: 'busybox', tag: '<none>' })).toBe('busybox')
  })

  it('镜像引用校验：合法 registry/tag/digest 通过', () => {
    for (const value of [
      'alpine',
      'nginx:1.25',
      'ghcr.io/owner/app:latest',
      'registry:5000/ns/app:v1',
      'nginx@sha256:' + 'a'.repeat(64),
    ]) {
      expect(isImageRef(value), value).toBeNull()
    }
  })

  it('镜像引用校验：空、空白、坏 tag、坏 digest、非法名都被挡住', () => {
    expect(isImageRef('')).toMatch(/不能为空/)
    expect(isImageRef('  ')).toMatch(/不能为空/)
    expect(isImageRef('-x')).toMatch(/不能以 - 开头/)
    expect(isImageRef('nginx:bad tag')).toMatch(/空白/)
    expect(isImageRef('nginx:')).toMatch(/tag/)
    expect(isImageRef('nginx:bad:tag')).toMatch(/镜像名不合法/)
    expect(isImageRef('nginx@sha256:short')).toMatch(/digest/)
    expect(isImageRef('nginx@md5:' + 'a'.repeat(32))).toMatch(/digest/)
    expect(isImageRef('/nginx')).toMatch(/镜像名不合法/)
    expect(isImageRef('nginx//app')).toMatch(/镜像名不合法/)
  })

  it('StatsFormat：数值转成人读的单位', () => {
    const items = statsItems({
      cpu_percent: 0.12,
      mem_usage_bytes: 1258291,
      mem_limit_bytes: 2147483648,
      mem_percent: 0.05,
      net_input_bytes: 1200,
      net_output_bytes: 3400,
      block_read_bytes: 0,
      block_write_bytes: 4500000,
      pids: 12,
      raw: {},
    })
    const byKey = Object.fromEntries(items.map((item) => [item.k, item.v]))
    expect(byKey.CPU).toBe('0.1%')
    expect(byKey['内存']).toBe('1.2 MB / 2.0 GB（0.1%）')
    expect(byKey['网络']).toBe('接收 1.2 KB / 发送 3.3 KB')
    expect(byKey['块 IO']).toBe('读 0 B / 写 4.3 MB')
    expect(byKey.PIDs).toBe('12')
  })

  it('StatsFormat：解析失败的字段退回原文，不显示 NaN', () => {
    const items = statsItems({
      raw: { CPUPerc: '0.1 %', MemUsage: '1MiB / 2GiB', NetIO: '1kB / 2kB', BlockIO: '0B / 0B', PIDs: '3' },
    })
    const byKey = Object.fromEntries(items.map((item) => [item.k, item.v]))
    expect(byKey.CPU).toBe('0.1 %')
    expect(byKey['内存']).toBe('1MiB / 2GiB')
    expect(byKey['网络']).toBe('1kB / 2kB')
    expect(byKey['块 IO']).toBe('0B / 0B')
    expect(byKey.PIDs).toBe('3')
  })

  it('日志行数：末尾换行不多算一行', () => {
    expect(logLineCount('')).toBe(0)
    expect(logLineCount('a\nb\n')).toBe(2)
    expect(logLineCount('a\nb')).toBe(2)
    expect(logLineCount(null)).toBe(0)
  })

  it('日志滚动：只在第一次滚到底；手动上翻后不再抢位置', () => {
    const element = { scrollHeight: 480, scrollTop: 0 }
    const flag = { current: false }
    expect(scrollLogOnce(element, flag)).toBe(true)
    expect(element.scrollTop).toBe(480)
    element.scrollTop = 24
    expect(scrollLogOnce(element, flag)).toBe(false)
    expect(element.scrollTop).toBe(24)
  })

  it('日志滚动：没有尺寸时不标记，下一次还有机会', () => {
    const element = { scrollHeight: 0, scrollTop: 0 }
    const flag = { current: false }
    expect(scrollLogOnce(element, flag)).toBe(false)
    expect(flag.current).toBe(false)
    element.scrollHeight = 100
    expect(scrollLogOnce(element, flag)).toBe(true)
    expect(element.scrollTop).toBe(100)
  })

  it('项目过滤：空项目原样，有项目只留该项目', () => {
    expect(filterByProject(LIST, '')).toHaveLength(3)
    expect(filterByProject(LIST, 'shop').map((item) => item.name)).toEqual(['web-nginx-1'])
    expect(filterByProject(LIST, 'missing')).toHaveLength(0)
    expect(filterByProject(null, 'shop')).toHaveLength(0)
  })

  it('名称过滤：大小写不敏感、两侧空白忽略，按包含匹配', () => {
    expect(filterByName(LIST, 'NGINX').map((item) => item.name)).toEqual(['web-nginx-1'])
    expect(filterByName(LIST, '  Web  ').map((item) => item.name)).toEqual(['web-nginx-1'])
    expect(filterByName(LIST, '1').map((item) => item.name)).toEqual(['web-nginx-1', 'db-1', 'cache-1'])
  })

  it('名称过滤：空名称原样返回，无匹配与空列表为空', () => {
    expect(filterByName(LIST, '')).toHaveLength(3)
    expect(filterByName(LIST, '   ')).toHaveLength(3)
    expect(filterByName(LIST, 'missing')).toHaveLength(0)
    expect(filterByName(null, 'web')).toHaveLength(0)
    expect(filterByName(undefined, 'web')).toHaveLength(0)
  })

  it('端口原文：空值就是空串，不编值', () => {
    expect(portsText('0.0.0.0:8080->80/tcp')).toBe('0.0.0.0:8080->80/tcp')
    expect(portsText(null)).toBe('')
  })

  it('Compose 可操作性：managed 明确且 file 非空即可，外部也原地操作；多文件与 file=null 只读', () => {
    const [shop, ext, ghost, multi] = COMPOSE
    expect(composeFile(shop)).toBe('/var/lib/zaobot/compose/shop/compose.yaml')
    expect(composeOperable(shop)).toBe(true)
    expect(composeExternal(shop)).toBe(false)
    expect(composeOperable(ext)).toBe(true)
    expect(composeExternal(ext)).toBe(true)
    expect(composeOperable(ghost)).toBe(false)
    expect(composeExternal(ghost)).toBe(true)
    expect(composeFile(ghost)).toBeNull()
    expect(composeOperable(multi)).toBe(false)
    expect(composeMultipleConfigFiles(multi)).toBe(true)
    expect(composeOperable({ name: 'x', managed: true, file: '' })).toBe(false)
    expect(composeOperable({ name: 'x', file: '/srv/x/compose.yaml' })).toBe(false)
    expect(
      composeOperable({ name: 'x', managed: true, file: '/srv/x/compose.yaml', multiple_config_files: true }),
    ).toBe(false)
  })

  it('Compose 配置文件状态：缺失/软链只读，未检查（旧接口）不误杀', () => {
    const missing: ComposeProject = {
      name: 'gone', managed: false, file: '/srv/gone/compose.yaml',
      file_exists: false, file_is_symlink: false,
    }
    const symlink: ComposeProject = {
      name: 'linked', managed: false, file: '/srv/linked/compose.yaml',
      file_exists: false, file_is_symlink: true,
    }
    const checked: ComposeProject = {
      name: 'ok', managed: true, file: '/srv/ok/compose.yaml',
      file_exists: true, file_is_symlink: false,
    }
    const unchecked: ComposeProject = { name: 'old', managed: false, file: '/srv/old/compose.yaml' }
    const nullChecked: ComposeProject = { ...unchecked, file_exists: null, file_is_symlink: null }

    expect(composeFileMissing(missing)).toBe(true)
    expect(composeFileSymlink(missing)).toBe(false)
    expect(composeFileMissing(symlink)).toBe(false)
    expect(composeFileSymlink(symlink)).toBe(true)
    expect(composeFileMissing(checked)).toBe(false)
    expect(composeFileSymlink(checked)).toBe(false)

    expect(composeOperable(missing)).toBe(false)
    expect(composeOperable(symlink)).toBe(false)
    expect(composeOperable(checked)).toBe(true)
    expect(composeOperable(unchecked)).toBe(true)
    expect(composeOperable(nullChecked)).toBe(true)

    expect(composeFileMissing(null)).toBe(false)
    expect(composeFileSymlink(undefined)).toBe(false)
    expect(
      composeOperable({ name: 'x', managed: true, file: '/srv/x/compose.yaml', file_exists: null }),
    ).toBe(true)
  })

  it('Compose 状态：0/0 是已停止，全部运行与部分运行', () => {
    expect(composeState({ name: 'a', container_count: 0, running_count: 0 })).toEqual({ lamp: 'off', label: '已停止' })
    expect(composeState({ name: 'a', container_count: 2, running_count: 0 })).toEqual({ lamp: 'off', label: '已停止' })
    expect(composeState({ name: 'a', container_count: 2, running_count: 2 })).toEqual({ lamp: 'ok', label: '全部运行' })
    expect(composeState({ name: 'a', container_count: 2, running_count: 1 })).toEqual({ lamp: 'warn', label: '部分运行' })
  })

  it('项目名校验与后端 ProjectName 规则一致', () => {
    expect(composeProjectError('myapp')).toBeNull()
    expect(composeProjectError('a-1_b')).toBeNull()
    expect(composeProjectError('MyApp')).toMatch(/小写字母或数字/)
    expect(composeProjectError('-lead')).toMatch(/小写字母或数字/)
    expect(composeProjectError('has space')).toMatch(/只允许/)
    expect(composeProjectError('x'.repeat(64))).toMatch(/过长/)
    expect(composeProjectError('')).toMatch(/不能为空/)
  })

  it('重名检查与后端同名拒绝的识别', () => {
    expect(composeNameTaken(COMPOSE, 'shop')).toBe(true)
    expect(composeNameTaken(COMPOSE, 'new')).toBe(false)
    const guard = '已有同名的 Compose 项目 ext（工作目录 /srv/ext）不是由面板创建的，面板不会接管或修改它。请换一个项目名。'
    expect(composeBackendNameTakenError({ report: [{ status: 'failed', error: guard }] })).toBe(guard)
    expect(composeBackendNameTakenError({ report: [{ status: 'failed', error: 'daemon 连接失败' }] })).toBeNull()
    expect(composeBackendNameTakenError(null)).toBeNull()
    expect(composeBackendNameTakenError({ report: [] })).toBeNull()
  })

  it('volumeSections 摘出多个 volumes 段并保留原文', () => {
    const yaml = [
      'services:',
      '  web:',
      '    image: nginx',
      '    volumes:',
      '      - /srv/data:/data',
      '      - ./conf:/etc/nginx/conf.d:ro',
      'volumes:',
      '  cache:',
    ].join('\n')
    const blocks = volumeSections(yaml)
    expect(blocks).toHaveLength(2)
    expect(blocks[0]).toContain('/srv/data:/data')
    expect(blocks[1].trim()).toBe('volumes:\n  cache:')
    expect(volumeSections('services:\n  web:\n    image: nginx\n')).toEqual([])
  })

  it('daemon 错误：状态码 503 或 daemon 文案都算', () => {
    expect(isDaemonError({ status: 503, message: 'x' })).toBe(true)
    expect(isDaemonError({ message: 'Docker daemon 无法连接' })).toBe(true)
    expect(isDaemonError({ message: '其它错误' })).toBe(false)
    expect(isDaemonError(null)).toBe(false)
    expect(errorText({ status: 500, message: '内部错误', hint: '详情已记入面板日志' })).toBe('内部错误（详情已记入面板日志）')
  })
})

describe('执行服务', () => {
  function fakeApi() {
    const calls: Array<{ method: string; path: string; body: unknown }> = []
    const responses: Record<string, unknown>[] = []
    const api = {
      post: async (path: string, body: unknown) => {
        calls.push({ method: 'POST', path, body })
        return responses.shift()
      },
    } as unknown as Api
    return { api, calls, responses }
  }

  it('normalizeParams：字符串/数字/布尔字符串化，null 丢弃，数组与对象抛错', () => {
    expect(normalizeParams({ name: 'db-1', force: false, count: 3, skip: null })).toEqual({
      name: 'db-1',
      force: 'false',
      count: '3',
    })
    expect(normalizeParams(null)).toEqual({})
    expect(() => normalizeParams({ list: [1] } as never)).toThrow(TypeError)
    expect(() => normalizeParams({ nested: {} } as never)).toThrow(TypeError)
  })

  it('failureText 给出失败的步骤名与原因', () => {
    expect(failureText({ status: 'failed', report: [{ name: '执行 stop', status: 'failed', error: 'daemon 拒绝' }] })).toBe('执行 stop：daemon 拒绝')
    expect(failureText({ status: 'failed', report: [] })).toBe('执行结果为 失败')
    expect(failureText(null)).toBe('执行结果为 未知')
  })

  it('dryThenRun 先预演后执行；预演失败不执行', async () => {
    const { createRuns } = await import('./runs')
    const first = fakeApi()
    first.responses.push({ run: { status: 'dry_run' } }, { run: { status: 'ok' } })
    const runs = createRuns({ api: first.api })
    const result = await runs.dryThenRun('image_pull', { image: 'nginx:1.27' })
    expect(result.ok).toBe(true)
    expect(result.stage).toBe('run')
    expect(first.calls.map((call) => (call.body as { dry_run: boolean }).dry_run)).toEqual([true, false])
    expect((first.calls[0].body as { params: unknown }).params).toEqual({ image: 'nginx:1.27' })

    const second = fakeApi()
    second.responses.push({ run: { status: 'failed', report: [{ name: '拉取镜像', status: 'failed', error: '镜像不存在' }] } })
    const failing = createRuns({ api: second.api })
    const stopped = await failing.dryThenRun('image_pull', { image: 'nginx:9.9' })
    expect(stopped.ok).toBe(false)
    expect(stopped.stage).toBe('dry')
    expect(second.calls).toHaveLength(1)
  })
})
describe('F-12 总览 / 镜像 / 反代预填 / 快速部署', () => {
  it('总览计数：停止 = 总数 - 运行中，df 条目直接取 entries', () => {
    const items: ContainerItem[] = [
      { name: 'a', state: 'running' },
      { name: 'b', state: 'exited' },
      { name: 'c', state: 'paused' },
    ]
    expect(containerSummary(items)).toEqual({ total: 3, running: 1, stopped: 2 })
    expect(containerSummary(null)).toEqual({ total: 0, running: 0, stopped: 0 })
    expect(dfEntries({ entries: [{ kind: 'Images', total_count: 8 }] })).toHaveLength(1)
    expect(dfEntries(null)).toEqual([])
    expect(dfEntries({})).toEqual([])
  })

  it('发布端口：取宿主端口，IPv4/IPv6 去重，未发布不算', () => {
    expect(publishedPorts('0.0.0.0:8080->80/tcp, :::8080->80/tcp')).toEqual([
      { host_port: 8080, container_port: '80/tcp' },
    ])
    expect(publishedPorts('127.0.0.1:5432->5432/tcp, 0.0.0.0:9000->9000/tcp')).toEqual([
      { host_port: 5432, container_port: '5432/tcp' },
      { host_port: 9000, container_port: '9000/tcp' },
    ])
    expect(publishedPorts('6379/tcp')).toEqual([])
    expect(publishedPorts('')).toEqual([])
    expect(publishedPorts(undefined)).toEqual([])
  })

  it('反代可用性：只有运行中且有发布端口才可用，并给出原因与目标', () => {
    const running: ContainerItem = { name: 'web', state: 'running', ports: '0.0.0.0:8080->80/tcp' }
    const exited: ContainerItem = { name: 'old', state: 'exited', ports: '0.0.0.0:8080->80/tcp' }
    const noPort: ContainerItem = { name: 'job', state: 'running', ports: '' }
    expect(proxyEligible(running)).toBe(true)
    expect(proxyTargetOf(running)).toEqual({ host: '127.0.0.1', port: 8080 })
    expect(proxyEligible(exited)).toBe(false)
    expect(proxyOffReason(exited)).toBe('只有运行中的容器可以接入网站')
    expect(proxyEligible(noPort)).toBe(false)
    expect(proxyOffReason(noPort)).toBe('容器没有发布端口，先映射端口再接入')
    expect(proxyTargetOf(noPort)).toBeNull()
    expect(proxyOffReason(null)).toBe('没有容器信息')
  })

  it('网站标签：只匹配 origin=docker 且 container.name 相同的站点', () => {
    const sites = [
      { domain: 'a.test', origin: 'docker', container: { name: 'web-1', port: 8080 } },
      { domain: 'b.test', origin: 'zaobot', container: { name: 'web-1', port: 8080 } },
      { domain: 'c.test', origin: 'docker', container: { name: 'db-1', port: 5432 } },
      { domain: 'd.test', origin: 'docker', container: null },
    ]
    expect(sitesForContainer(sites, 'web-1').map((site) => site.domain)).toEqual(['a.test'])
    expect(sitesForContainer(sites, 'nope')).toEqual([])
    expect(sitesForContainer(null, 'web-1')).toEqual([])
  })

  it('镜像使用关系：used_count 缺失时退回 used_by 长度', () => {
    expect(imageUsedCount({ used_count: 2, used_by: ['a'] })).toBe(2)
    expect(imageUsedCount({ used_by: ['a', 'b'] })).toBe(2)
    expect(imageUsedCount({})).toBe(0)
    expect(imageUsedCount(null)).toBe(0)
  })

  it('镜像筛选：全部 / 已用 / 未用 / 可清理 / 保留；缺 cleanable 时按规则算', () => {
    const used: ImageItem = { used_count: 1, cleanable: false }
    const unused: ImageItem = { used_count: 0, cleanable: true }
    const kept: ImageItem = { used_count: 0, keep: true, cleanable: false }
    const empty: ImageItem = { used_by: [] }
    expect(imageMatchesFilter(used, 'used')).toBe(true)
    expect(imageMatchesFilter(used, 'unused')).toBe(false)
    expect(imageMatchesFilter(unused, 'unused')).toBe(true)
    expect(imageMatchesFilter(kept, 'keep')).toBe(true)
    expect(imageMatchesFilter(kept, 'cleanable')).toBe(false)
    expect(imageCleanable(empty)).toBe(true)
    expect(countImages([used, unused, kept], 'all')).toBe(3)
    expect(countImages([used, unused, kept], 'cleanable')).toBe(1)
  })

  it('备注长度按字符（码点）计，超过 200 给同一句错误', () => {
    expect(imageNoteLength('中文')).toBe(2)
    expect(imageNoteLength('😀')).toBe(1)
    expect(imageNoteError('中'.repeat(200))).toBeNull()
    expect(imageNoteError('中'.repeat(201))).toBe('备注最多 200 个字符')
  })

  it('.env 行格式：注释与 KEY=值/裸 KEY 通过，带空格或无键匹配的行被拒', () => {
    expect(envContentError('')).toBeNull()
    expect(envContentError('# 注释\nTOKEN=abc\nexport DB_HOST=127.0.0.1\nEMPTY=\nBARE')).toBeNull()
    expect(envContentError('not a key')).toBe('第 1 行不像 .env（应写成 KEY=值 或注释）。')
    expect(envContentError('GOOD=1\nbad line')).toBe('第 2 行不像 .env（应写成 KEY=值 或注释）。')
    expect(envContentError('A=1\0')).toBe('.env 不能包含 NUL 字符。')
  })

  it('快速部署参数：env 留空不传 env_content，非空原样传入', () => {
    expect(composeDeployParams('app', 'services: {}', '')).toEqual({
      project: 'app',
      file_content: 'services: {}',
    })
    expect(composeDeployParams('app', 'services: {}', '  \n')).toEqual({
      project: 'app',
      file_content: 'services: {}',
    })
    expect(composeDeployParams('app', 'services: {}', 'TOKEN=secret')).toEqual({
      project: 'app',
      file_content: 'services: {}',
      env_content: 'TOKEN=secret',
    })
  })
})
