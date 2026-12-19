import { describe, expect, it } from 'vitest'
import { buildSearchResults, pushRecentPath } from './global-search'
import { normalizeTimezones } from './system'
import type { Site } from './sites'
import type { Cert } from './certs'
import type { DbConnection } from './db'
import type { ContainerItem } from './containers'

const SITE = {
  domain: 'old.example.com',
  server_names: ['www.old.example.com'],
  kind: 'php',
  root: '/var/www/old',
  redirect_target: 'https://new.example.com/',
  redirect_status: 302,
} as Site

const CERT = {
  id: 'c1',
  name: 'wildcard',
  domain: '*.example.com',
  source: 'acme',
  days_left: 12,
  not_after: 0,
} as Cert

const DB = {
  id: 'd_app',
  name: '应用库',
  engine: 'postgres',
  host: '10.0.0.5',
  port: 5432,
  username: 'app',
} as DbConnection

const CONTAINER = {
  name: 'web-nginx-1',
  image: 'nginx:1.25',
  compose_project: 'shop',
} as ContainerItem

const CONTAINER_DB = {
  name: 'db-1',
  image: 'postgres:16',
  compose_project: null,
} as ContainerItem

describe('全局搜索数据层', () => {
  it('空查询只给页面与动作，不倾倒资源列表', () => {
    const groups = buildSearchResults({ sites: [SITE], certs: [CERT], connections: [DB] })
    expect(groups.map((group) => group.kind)).toEqual(['page', 'action'])
    expect(groups[0].items.length).toBeGreaterThan(3)
  })

  it('按域名/备注/根目录匹配站点，href 进详情', () => {
    const groups = buildSearchResults({ query: 'old.example', sites: [SITE] })
    const site = groups.find((group) => group.kind === 'site')
    expect(site?.items[0]).toMatchObject({
      title: 'old.example.com',
      href: '/sites/old.example.com',
      badge: '重定向',
    })
    expect(site?.items[0].subtitle).toContain('302 → https://new.example.com/')
    expect(groups.find((group) => group.kind === 'cert')).toBeUndefined()
  })

  it('证书与数据库连接只在查询时出现，且 href 可用', () => {
    const cert = buildSearchResults({ query: 'wildcard', sites: [], certs: [CERT], connections: [] })
    expect(cert.find((group) => group.kind === 'cert')?.items[0].href).toBe('/sites?view=certs')
    const db = buildSearchResults({ query: '10.0.0.5', sites: [], certs: [], connections: [DB] })
    expect(db.find((group) => group.kind === 'database')?.items[0].href).toContain(
      '/databases?connection=d_app&engine=postgres&tab=databases',
    )
  })

  it('容器只在查询时出现，按名称命中并带 name 深链，排在站点之前', () => {
    const groups = buildSearchResults({
      query: 'web',
      containers: [CONTAINER, CONTAINER_DB],
      sites: [{ domain: 'web.example.com', server_names: ['web.example.com'], kind: 'php', root: '/var/www/web' } as Site],
    })
    const kinds = groups.map((group) => group.kind)
    const container = groups.find((group) => group.kind === 'container')
    expect(container?.label).toBe('容器')
    expect(container?.items[0]).toMatchObject({
      title: 'web-nginx-1',
      subtitle: 'nginx:1.25 · shop',
      href: '/containers?tab=containers&name=web-nginx-1',
      badge: '容器',
    })
    expect(kinds.indexOf('container')).toBeGreaterThan(-1)
    expect(kinds.indexOf('container')).toBeLessThan(kinds.indexOf('site'))
  })

  it('容器 href 对名称做 URL 编码', () => {
    const groups = buildSearchResults({
      query: 'api',
      containers: [{ name: 'api web', image: 'nginx:1.25' }],
    })
    expect(groups.find((group) => group.kind === 'container')?.items[0].href).toBe(
      '/containers?tab=containers&name=api%20web',
    )
  })

  it('空查询或无匹配时不出现容器组；镜像与 compose 项目也能命中', () => {
    expect(buildSearchResults({ containers: [CONTAINER] }).map((group) => group.kind)).toEqual([
      'page',
      'action',
    ])
    const miss = buildSearchResults({ query: 'no-such-container', containers: [CONTAINER] })
    expect(miss.some((group) => group.kind === 'container')).toBe(false)

    const byImage = buildSearchResults({ query: 'nginx', containers: [CONTAINER] })
    expect(byImage.find((group) => group.kind === 'container')?.items[0].title).toBe('web-nginx-1')
    const byProject = buildSearchResults({ query: 'shop', containers: [CONTAINER] })
    expect(byProject.find((group) => group.kind === 'container')?.items[0].title).toBe('web-nginx-1')
  })

  it('页面与动作可按中文/英文关键词搜到', () => {
    const page = buildSearchResults({ query: '备份' })
    expect(page.flatMap((group) => group.items).some((item) => item.href === '/settings?tab=backup')).toBe(true)
    const tz = buildSearchResults({ query: 'timezone' })
    expect(tz.flatMap((group) => group.items).some((item) => item.href === '/settings?tab=system')).toBe(true)
  })

  it('搜索「连接器」命中应用页（路由关键词）', () => {
    const pages = buildSearchResults({ query: '连接器' }).find((group) => group.kind === 'page')
    expect(pages?.items.some((item) => item.title === '应用' && item.href === '/assistants/apps')).toBe(true)
  })

  it('搜索「浏览器」命中应用页（路由关键词）', () => {
    const pages = buildSearchResults({ query: '浏览器' }).find((group) => group.kind === 'page')
    expect(pages?.items.some((item) => item.title === '应用' && item.href === '/assistants/apps')).toBe(true)
  })

  it('normalizeTimezones 只保留合法名并排序', () => {
    expect(normalizeTimezones(['UTC', 'Asia/Shanghai', 'bad zone', 'Asia//X', 3])).toEqual([
      'Asia/Shanghai',
      'UTC',
    ])
    expect(normalizeTimezones(null)).toEqual([])
  })

  it('pushRecentPath 置顶去重、截断 5 条并忽略空值', () => {
    expect(pushRecentPath(['/sites', '/files'], '/security')).toEqual(['/security', '/sites', '/files'])
    expect(pushRecentPath(['/security', '/files'], '/files')).toEqual(['/files', '/security'])
    expect(pushRecentPath(['/a', '/b', '/c', '/d', '/e'], '/f')).toEqual(['/f', '/a', '/b', '/c', '/d'])
    expect(pushRecentPath(['/sites'], '  ')).toEqual(['/sites'])
    expect(pushRecentPath(['', '  ', '/sites'], '/files')).toEqual(['/files', '/sites'])
  })

  it('最近访问组置顶且顺序保持，页面组不重复这些路径', () => {
    const groups = buildSearchResults({ recent: ['/security', '/files', '/sites/unknown'] })
    expect(groups[0].kind).toBe('recent')
    expect(groups[0].label).toBe('最近访问')
    expect(groups[0].items.map((item) => item.href)).toEqual(['/security', '/files'])
    expect(groups[0].items[0]).toMatchObject({
      id: 'recent:/security',
      kind: 'recent',
      title: '安全',
      subtitle: '/security',
      badge: '最近',
    })
    const pages = groups.find((group) => group.kind === 'page')
    expect(pages?.items.some((item) => item.href === '/security' || item.href === '/files')).toBe(false)
  })

  it('模糊排序：前缀先于子串、词边界先于普通子串、支持子序列', () => {
    const actions = buildSearchResults({ query: '安全' }).find((group) => group.kind === 'action')
    expect(actions?.items[0]?.title).toBe('安全检测')

    const makeSite = (domain: string) =>
      ({ domain, server_names: [domain], kind: 'php', root: '/var/www/app' }) as Site
    const sites = buildSearchResults({
      query: '安全',
      sites: [makeSite('服务器安全.example.com'), makeSite('安全.example.com')],
    }).find((group) => group.kind === 'site')
    expect(sites?.items.map((item) => item.title)).toEqual([
      '安全.example.com',
      '服务器安全.example.com',
    ])

    const waf = buildSearchResults({ query: 'waf' }).find((group) => group.kind === 'action')
    expect(waf?.items[0]?.title).toBe('WAF')

    const seq = buildSearchResults({ query: '定任' })
    expect(seq.flatMap((group) => group.items).some((item) => item.href === '/timers')).toBe(true)
  })

  it('空查询保留最近访问组；没有最近访问时行为与现状一致', () => {
    expect(buildSearchResults({ recent: ['/security'] }).map((group) => group.kind)).toEqual([
      'recent',
      'page',
      'action',
    ])
    expect(buildSearchResults({}).map((group) => group.kind)).toEqual(['page', 'action'])
  })
})
