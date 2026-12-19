import { describe, expect, it } from 'vitest'
import routePaths from './route-paths.json'
import { ROUTES, labelForPath, matchRoute, navActive, navHref, navRoutes, pageLabelForLocation, shortcutRoutes, visibleGroups } from './routes'
describe('路由表', () => {
  it('路径与快捷键不再包含自动化组', () => {
    const map = Object.fromEntries(shortcutRoutes().map((route) => [route.key, route.path]))
    expect(map).toEqual({
      o: '/',
      a: '/bot',
      s: '/sites',
      c: '/containers',
      d: '/databases',
      f: '/files',
      m: '/metrics',
      x: '/security',
      v: '/services',
      ',': '/settings',
    })
    expect(ROUTES.map((route) => route.path)).toContain('/settings/:section')
    expect(ROUTES.some((route) => route.path.startsWith('/automation'))).toBe(false)
    expect(ROUTES.find((route) => route.path === '/services')?.group).toBe('sys')
    expect(ROUTES.find((route) => route.path === '/services')?.label).toBe('服务与进程')
    expect(ROUTES.find((route) => route.path === '/disks')?.group).toBe('sys')
    expect(ROUTES.find((route) => route.path === '/disks')?.label).toBe('磁盘')
    expect(ROUTES.find((route) => route.path === '/users')?.group).toBe('sys')
    expect(ROUTES.find((route) => route.path === '/users')?.label).toBe('用户')
    expect(ROUTES.find((route) => route.path === '/network')?.group).toBe('sys')
    expect(ROUTES.find((route) => route.path === '/network')?.label).toBe('网络')
    expect(ROUTES.find((route) => route.path === '/network')?.key).toBeUndefined()
    expect(ROUTES.find((route) => route.path === '/timers')?.group).toBe('bot')
    expect(ROUTES.find((route) => route.path === '/timers')?.label).toBe('定时任务')
    expect(ROUTES.find((route) => route.path === '/timers')?.key).toBeUndefined()
  })

  it('路径清单与 route-paths.json 完全一致（28 条、顺序一致）', () => {
    expect(ROUTES.map((route) => route.path)).toEqual(routePaths)
    expect(ROUTES).toHaveLength(28)
    expect(routePaths).toHaveLength(28)
  })

  it('Bot 组紧接值班，包含对话、Bot 子页、应用与定时任务', () => {
    expect(visibleGroups().map((group) => [group.id, group.label])).toEqual([
      ['duty', '值班'],
      ['bot', 'Bot'],
      ['res', '资源'],
      ['guard', '保障'],
      ['security', '安全'],
      ['sys', '系统'],
    ])
    expect(visibleGroups().find((group) => group.id === 'bot')?.items.map((item) => [item.label, navHref(item)])).toEqual([
      ['对话', '/bot'],
      ['能做什么', '/bot?tab=abilities'],
      ['记忆', '/bot?tab=memory'],
      ['例行任务', '/bot?tab=routines'],
      ['设置', '/bot?tab=settings'],
      ['应用', '/assistants/apps'],
      ['定时任务', '/timers'],
      ['知识库', '/assistants/knowledge'],
    ])
    expect(visibleGroups().find((group) => group.id === 'sys')?.items.map((item) => item.path)).not.toContain('/timers')
    expect(visibleGroups().find((group) => group.id === 'duty')?.items.map((item) => item.path)).toEqual(['/'])
  })

  it('应用页整合预设、技能与连接器', () => {
    const browse = ROUTES.find((route) => route.path === '/assistants/apps')
    expect(browse).toMatchObject({
      page: 'assistants',
      group: 'bot',
      label: '应用',
    })
    expect(browse?.keywords).toEqual(['预设', '技能', '连接器', 'MCP', '浏览器'])

    const items = visibleGroups().find((group) => group.id === 'bot')!.items
    const apps = items.find((item) => item.label === '应用')!
    expect(apps.path).toBe('/assistants/apps')
    // 应用整合页：任意 ?tab= 都按精确路径高亮。
    expect(navActive(apps, '/assistants/apps', '')).toBe(true)
    expect(navActive(apps, '/assistants/apps', '?tab=presets')).toBe(true)
    expect(navActive(apps, '/assistants/apps', '?tab=skills')).toBe(true)
    expect(navActive(apps, '/assistants/apps', '?tab=connectors')).toBe(true)
    expect(navActive(apps, '/assistants', '')).toBe(false)
    expect(pageLabelForLocation('/assistants/apps', '?tab=connectors')).toBe('应用')

    for (const path of ['/assistants/presets', '/assistants/skills', '/assistants/connectors']) {
      expect(ROUTES.some((route) => route.path === path)).toBe(false)
    }
  })

  it('记忆与设置入口按 ?tab= 精确高亮，对话只在无页签时高亮', () => {
    const items = visibleGroups().find((group) => group.id === 'bot')!.items
    const memory = items.find((item) => item.label === '记忆')!
    const settings = items.find((item) => item.label === '设置')!
    const chat = items.find((item) => item.label === '对话')!

    expect(navActive(memory, '/bot', '?tab=memory')).toBe(true)
    expect(navActive(chat, '/bot', '?tab=memory')).toBe(false)
    expect(navActive(settings, '/bot', '?tab=settings')).toBe(true)
    expect(pageLabelForLocation('/bot', '?tab=memory')).toBe('记忆')
    expect(pageLabelForLocation('/bot', '?tab=settings')).toBe('设置')
    expect(pageLabelForLocation('/bot', '?tab=routines')).toBe('例行任务')
    expect(pageLabelForLocation('/bot', '')).toBe('对话')
    expect(navActive(chat, '/bot', '?bot=bot_default_1')).toBe(true)
    expect(navActive(memory, '/bot', '?bot=bot_default_1')).toBe(false)
    expect(navActive(chat, '/bot', '?tab=abilities')).toBe(false)
    expect(navHref(memory)).toBe('/bot?tab=memory')
    expect(navHref(chat)).toBe('/bot')
  })

  it('待批准页在保障组且无快捷键', () => {
    const approvals = ROUTES.find((route) => route.path === '/approvals')
    expect(approvals).toMatchObject({
      page: 'approvals',
      group: 'guard',
      label: '待批准',
    })
    expect(approvals?.key).toBeUndefined()
  })

  it('日志与告警页在保障组、无快捷键且已迁移', () => {
    const logs = ROUTES.find((route) => route.path === '/logs')
    expect(logs).toMatchObject({ page: 'logs', group: 'guard', label: '日志与告警' })
    expect(logs?.key).toBeUndefined()
  })

  it('静态段优先于参数段，隐藏参数路由沿用父标签', () => {
    const domain = matchRoute('/sites/example.com')
    expect(domain?.route.path).toBe('/sites/:domain')
    expect(domain?.params.domain).toBe('example.com')
    expect(matchRoute('/sites')?.route.path).toBe('/sites')

    expect(labelForPath('/settings/account')).toBe('设置')
    expect(labelForPath('/sites/example.com')).toBe('网站')
    expect(labelForPath('/security/firewall')).toBe('防火墙')
    expect(labelForPath('/security/waf')).toBe('WAF')
    expect(labelForPath('/security/ssh')).toBe('SSH管理')
    expect(labelForPath('/security/audit')).toBe('检测')
    expect(labelForPath('/nope')).toBe('页面不存在')
  })

  it('安全组侧栏直接展示四个能力，父入口隐藏但快捷键保留', () => {
    const security = visibleGroups().find((group) => group.id === 'security')
    expect(security?.items.map((item) => [item.path, item.label])).toEqual([
      ['/security/firewall', '防火墙'],
      ['/security/waf', 'WAF'],
      ['/security/ssh', 'SSH管理'],
      ['/security/audit', '检测'],
    ])
    expect(navRoutes().some((route) => route.path === '/security')).toBe(false)
    expect(shortcutRoutes().find((route) => route.key === 'x')?.path).toBe('/security')
  })
})