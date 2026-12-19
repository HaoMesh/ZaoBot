/* 用户与权限只读页的数据层（M22-06）：过滤、搜索、排序、格式化与未知值。 */

import { describe, expect, it } from 'vitest'
import {
  USER_FILTERS,
  USER_SORTS,
  compareUsers,
  filterUsers,
  formatGecos,
  formatGroups,
  formatHome,
  formatHomeMeta,
  formatId,
  formatMode,
  formatPrimaryGroup,
  formatShell,
  formatSudo,
  formatUserType,
  groupsOf,
  homeKindLabel,
  homeStatusLabel,
  matchesUserFilter,
  normalizeFilter,
  normalizeSort,
  searchUsers,
  sortUsers,
  totalUsers,
  userFlags,
  userName,
  type UserItem,
} from './users'

const ROOT: UserItem = {
  name: 'root',
  uid: 0,
  gid: 0,
  gecos: 'root',
  home: '/root',
  shell: '/bin/bash',
  groups: ['root'],
  primary_group: 'root',
  is_system: true,
  sudo_member: false,
  home_exists: true,
  home_kind: 'dir',
  home_mode: '0700',
  home_uid: 0,
  home_gid: 0,
}

const ALICE: UserItem = {
  name: 'alice',
  uid: 1000,
  gid: 1000,
  gecos: 'Alice A.',
  home: '/home/alice',
  shell: '/bin/bash',
  groups: ['alice', 'sudo', 'wheel'],
  primary_group: 'alice',
  is_system: false,
  sudo_member: true,
  home_exists: true,
  home_kind: 'dir',
  home_mode: '0750',
  home_uid: 1000,
  home_gid: 1000,
}

const BOB: UserItem = {
  name: 'bob',
  uid: 1001,
  gid: 1001,
  gecos: 'Bob',
  home: '/home/bob',
  shell: '/bin/sh',
  groups: ['bob', 'users'],
  primary_group: 'bob',
  is_system: false,
  sudo_member: false,
  home_exists: false,
  home_kind: 'missing',
}

const NOBODY: UserItem = {
  name: 'nobody',
  uid: 65534,
  gid: 65534,
  gecos: 'nobody',
  home: '/nonexistent',
  shell: '/usr/sbin/nologin',
  groups: [],
  is_system: true,
  sudo_member: false,
  home_exists: null,
  home_kind: 'unknown',
}

const ALL = [BOB, ROOT, NOBODY, ALICE]

describe('过滤与搜索', () => {
  it('全部 / 人类 / 系统 / sudo 只看匹配项，未知不冒充人类', () => {
    expect(filterUsers(ALL, 'all')).toHaveLength(4)
    expect(filterUsers(ALL, 'human').map(userName).sort()).toEqual(['alice', 'bob'])
    expect(filterUsers(ALL, 'system').map(userName).sort()).toEqual(['nobody', 'root'])
    expect(filterUsers(ALL, 'sudo').map(userName)).toEqual(['alice'])
    expect(matchesUserFilter({ name: 'unknown' }, 'human')).toBe(false)
    expect(matchesUserFilter({ name: 'unknown' }, 'system')).toBe(false)
    expect(matchesUserFilter({ name: 'unknown' }, 'sudo')).toBe(false)
    expect(filterUsers(null, 'all')).toEqual([])
  })

  it('搜索用户名 / GECOS / 组 / shell / 家目录 / UID，大小写不敏感', () => {
    expect(searchUsers(ALL, 'alice').map(userName)).toEqual(['alice'])
    expect(searchUsers(ALL, 'ALICE A.').map(userName)).toEqual(['alice'])
    expect(searchUsers(ALL, 'wheel').map(userName)).toEqual(['alice'])
    expect(searchUsers(ALL, 'nologin').map(userName)).toEqual(['nobody'])
    expect(searchUsers(ALL, '/home/bob').map(userName)).toEqual(['bob'])
    expect(searchUsers(ALL, '65534').map(userName)).toEqual(['nobody'])
    expect(searchUsers(ALL, '   ')).toHaveLength(4)
    expect(searchUsers(ALL, 'no-such-user')).toEqual([])
    expect(searchUsers(ALL, 'alice')[0]).toBe(ALICE)
  })

  it('过滤与搜索可以组合', () => {
    expect(filterUsers(searchUsers(ALL, 'sudo'), 'system')).toEqual([])
    expect(filterUsers(searchUsers(ALL, 'sudo'), 'human').map(userName)).toEqual(['alice'])
  })

  it('过滤 / 排序的非法值回落到默认', () => {
    expect(normalizeFilter('system')).toBe('system')
    expect(normalizeFilter('human')).toBe('human')
    expect(normalizeFilter('sudo')).toBe('sudo')
    expect(normalizeFilter('nope')).toBe('all')
    expect(normalizeFilter(undefined)).toBe('all')
    expect(normalizeSort('uid')).toBe('uid')
    expect(normalizeSort('gid')).toBe('gid')
    expect(normalizeSort('nope')).toBe('name')
    expect(normalizeSort(null)).toBe('name')
  })

  it('过滤与排序选项文案固定', () => {
    expect(USER_FILTERS.map((item) => item.id)).toEqual(['all', 'human', 'system', 'sudo'])
    expect(USER_SORTS.map((item) => item.id)).toEqual(['name', 'uid', 'gid'])
  })
})

describe('排序', () => {
  it('默认按用户名升序，不修改原数组', () => {
    const input = [...ALL]
    const sorted = sortUsers(input, 'name')
    expect(sorted.map(userName)).toEqual(['alice', 'bob', 'nobody', 'root'])
    expect(input.map(userName)).toEqual(['bob', 'root', 'nobody', 'alice'])
    expect(sorted).not.toBe(input)
  })

  it('UID / GID 升序，未知排最后，0 是已知值', () => {
    const withUnknown: UserItem[] = [...ALL, { name: 'zzz', uid: null, gid: undefined }]
    expect(sortUsers(withUnknown, 'uid').map(userName)).toEqual([
      'root',
      'alice',
      'bob',
      'nobody',
      'zzz',
    ])
    expect(sortUsers(ALL, 'gid').map(userName)).toEqual(['root', 'alice', 'bob', 'nobody'])
    expect(compareUsers(ROOT, ALICE, 'uid')).toBeLessThan(0)
    expect(compareUsers({ name: 'a', uid: null }, BOB, 'uid')).toBeGreaterThan(0)
    expect(compareUsers(null, undefined, 'name')).toBe(0)
  })

  it('同值时按用户名升序，界面稳定', () => {
    const a: UserItem = { name: 'zeta', uid: 1000 }
    const b: UserItem = { name: 'alpha', uid: 1000 }
    expect(sortUsers([a, b], 'uid').map(userName)).toEqual(['alpha', 'zeta'])
  })
})

describe('格式化', () => {
  it('UID / GID：0 合法，缺失显示 —', () => {
    expect(formatId(0)).toBe('0')
    expect(formatId(1000)).toBe('1000')
    expect(formatId('1001')).toBe('1001')
    expect(formatId(null)).toBe('—')
    expect(formatId(undefined)).toBe('—')
    expect(formatId(-1)).toBe('—')
    expect(formatId('abc')).toBe('—')
  })

  it('系统 / 人类 / sudo 文案明确边界', () => {
    expect(formatUserType(ROOT)).toBe('系统')
    expect(formatUserType(ALICE)).toBe('人类')
    expect(formatUserType({ name: 'x' })).toBe('未知')
    expect(formatSudo(ALICE)).toBe('sudo/wheel 组成员')
    expect(formatSudo(BOB)).toBe('不在 sudo/wheel 组')
    expect(formatSudo({ name: 'x' })).toBe('未知')
  })

  it('组、家目录、shell、GECOS、主组与 mode 的缺失值', () => {
    expect(formatGroups(ALICE)).toBe('alice, sudo, wheel')
    expect(formatGroups(NOBODY)).toBe('—')
    expect(groupsOf({ groups: ['a', '', 3 as unknown as string] })).toEqual(['a'])
    expect(formatHome(ALICE)).toBe('/home/alice')
    expect(formatHome({})).toBe('—')
    expect(formatShell(ALICE)).toBe('/bin/bash')
    expect(formatGecos(ALICE)).toBe('Alice A.')
    expect(formatGecos({ gecos: '   ' })).toBe('—')
    expect(formatPrimaryGroup(ALICE)).toBe('alice')
    expect(formatPrimaryGroup({})).toBe('—')
    expect(formatMode('0755')).toBe('0755')
    expect(formatMode(null)).toBe('—')
  })

  it('家目录状态：目录 / 文件 / 符号链接 / 缺失 / 未知', () => {
    expect(homeKindLabel('dir')).toBe('目录')
    expect(homeKindLabel('file')).toBe('普通文件')
    expect(homeKindLabel('symlink')).toBe('符号链接（未跟随）')
    expect(homeKindLabel('missing')).toBe('不存在')
    expect(homeKindLabel('unknown')).toBe('未知（无权限或读取失败）')
    expect(homeKindLabel('weird')).toBe('未知')
    expect(homeStatusLabel(ALICE)).toBe('目录')
    expect(homeStatusLabel(BOB)).toBe('不存在')
    expect(homeStatusLabel(NOBODY)).toBe('未知（无权限或读取失败）')
    expect(homeStatusLabel({})).toBe('未知')
    expect(homeStatusLabel({ home_exists: null, home_kind: 'dir' })).toBe('未知')
  })

  it('家目录元数据只显示已知字段', () => {
    expect(formatHomeMeta(ALICE)).toBe('mode 0750 · uid 1000 · gid 1000')
    expect(formatHomeMeta({ home_exists: true })).toBe('—')
    expect(formatHomeMeta({ home_mode: '0700' })).toBe('mode 0700')
  })

  it('重复 / UID 0 标记', () => {
    expect(userFlags({ name: 'x' })).toEqual([])
    expect(
      userFlags({ name: 'x', uid_zero: true, duplicate_name: true, duplicate_uid: true }),
    ).toEqual(['UID 0', '重复用户名', '重复 UID'])
  })

  it('总数优先 returned，其次 summary.total，最后 items 长度', () => {
    expect(totalUsers({ returned: 9, summary: { total: 4 }, items: ALL })).toBe(9)
    expect(totalUsers({ summary: { total: 4 }, items: ALL })).toBe(4)
    expect(totalUsers({ items: ALL })).toBe(4)
    expect(totalUsers(null)).toBe(0)
    expect(totalUsers({ returned: -1, items: ALL })).toBe(4)
  })
})
