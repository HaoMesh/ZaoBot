import { describe, expect, it } from 'vitest'
import {
  DISK_FILTERS,
  DISK_OPTIONS_DISPLAY_CHARS,
  DISK_PROTECTED_MOUNTS,
  DISK_SORTS,
  blockDeviceTypeLabel,
  compareDisks,
  defaultMountTarget,
  diskDeviceStatusLabel,
  diskMountParams,
  diskRemountParams,
  diskUnmountParams,
  filterDisks,
  filterUnmountedDevices,
  formatDiskBytes,
  formatDiskPercent,
  formatInodeCount,
  formatInodeCountFull,
  formatMountOptions,
  inodeAvailable,
  inodePercentOf,
  isProtectedMount,
  matchesDiskFilter,
  mountActionBlockedReason,
  normalizeFilter,
  normalizeSort,
  pseudoFsNote,
  readOnlyLabel,
  removableLabel,
  sortDisks,
  totalMounts,
  usagePercentOf,
  type DiskDevice,
  type DiskItem,
} from './disks'

const GIB = 1024 * 1024 * 1024

describe('磁盘格式化', () => {
  it('字节 / KiB / GiB：0 是 0 B，未知是 —，不把未知写成 0', () => {
    expect(formatDiskBytes(0)).toBe('0 B')
    expect(formatDiskBytes(512)).toBe('512 B')
    expect(formatDiskBytes(1024)).toBe('1.0 KiB')
    expect(formatDiskBytes(100 * GIB)).toBe('100.0 GiB')
    expect(formatDiskBytes(1024 * GIB)).toBe('1.0 TiB')
    for (const missing of [null, undefined, '', 'abc', Number.NaN, Number.POSITIVE_INFINITY, -1]) {
      expect(formatDiskBytes(missing), String(missing)).toBe('—')
    }
  })

  it('百分比保留 1 位、夹在 0–100；未知是 —', () => {
    expect(formatDiskPercent(80)).toBe('80.0%')
    expect(formatDiskPercent(80.04)).toBe('80.0%')
    expect(formatDiskPercent(0)).toBe('0.0%')
    expect(formatDiskPercent(120)).toBe('100.0%')
    expect(formatDiskPercent(-5)).toBe('0.0%')
    for (const missing of [null, undefined, '', 'abc', Number.NaN]) {
      expect(formatDiskPercent(missing), String(missing)).toBe('—')
    }
  })

  it('inode 数量紧凑显示，完整值另给 title；未知是 —', () => {
    expect(formatInodeCount(0)).toBe('0')
    expect(formatInodeCount(999)).toBe('999')
    expect(formatInodeCount(1000)).toBe('1.0K')
    expect(formatInodeCount(1234567)).toBe('1.2M')
    expect(formatInodeCount(2720411)).toBe('2.7M')
    expect(formatInodeCount(14761984)).toBe('14.8M')
    expect(formatInodeCount(12.9)).toBe('12')
    expect(formatInodeCountFull(2720411)).toBe('2,720,411')
    expect(formatInodeCountFull(14761984)).toBe('14,761,984')
    expect(formatInodeCountFull(999)).toBe('999')
    for (const missing of [null, undefined, '', 'abc', -1]) {
      expect(formatInodeCount(missing), String(missing)).toBe('—')
      expect(formatInodeCountFull(missing), String(missing)).toBe('—')
    }
  })

  it('挂载选项按字符截断，空值显示 —', () => {
    expect(formatMountOptions('rw,relatime')).toBe('rw,relatime')
    expect(formatMountOptions('rw,password=<redacted>,token=<redacted>')).toBe(
      'rw,password=<redacted>,token=<redacted>',
    )
    expect(formatMountOptions('   ')).toBe('—')
    expect(formatMountOptions(null)).toBe('—')
    const long = 'rw,' + 'x'.repeat(DISK_OPTIONS_DISPLAY_CHARS + 20)
    const shown = formatMountOptions(long)
    expect([...shown].length).toBe(DISK_OPTIONS_DISPLAY_CHARS + 1)
    expect(shown.endsWith('…')).toBe(true)
    expect(formatMountOptions(long, 5)).toBe('rw,xx…')
  })

  it('只读 / 可移动 / 伪文件系统文案：未知显式写出', () => {
    expect(readOnlyLabel({ read_only: true })).toBe('只读')
    expect(readOnlyLabel({ read_only: false })).toBe('可写')
    expect(readOnlyLabel({ read_only: null })).toBe('只读状态未知')
    expect(readOnlyLabel({})).toBe('只读状态未知')
    expect(removableLabel({ removable: true })).toBe('可移动')
    expect(removableLabel({ removable: false })).toBe('')
    expect(pseudoFsNote(2)).toContain('2 个伪文件系统')
    expect(pseudoFsNote(0)).toBe('')
    expect(pseudoFsNote(null)).toBe('')
  })

  it('使用率 / inode 使用率：null 保持 null', () => {
    expect(usagePercentOf({ used_percent: 80 })).toBe(80)
    expect(usagePercentOf({ used_percent: null })).toBeNull()
    expect(usagePercentOf({})).toBeNull()
    expect(inodePercentOf({ inodes_percent: 0 })).toBe(0)
    expect(inodePercentOf({ inodes_percent: null })).toBeNull()
    expect(inodePercentOf({})).toBeNull()
  })

  it('inode 可用性要求三个计数都是真实数字', () => {
    expect(inodeAvailable({ inodes_total: 100, inodes_used: 40, inodes_free: 60 })).toBe(true)
    expect(inodeAvailable({ inodes_total: 100, inodes_used: 40, inodes_free: null })).toBe(false)
    expect(inodeAvailable({ inodes_total: 0, inodes_used: 0, inodes_free: 0 })).toBe(false)
    expect(inodeAvailable({})).toBe(false)
  })
})

describe('磁盘排序', () => {
  const items: DiskItem[] = [
    { mount: '/z', used_percent: null, inodes_percent: 50 },
    { mount: '/a', used_percent: 10, inodes_percent: null },
    { mount: '/b', used_percent: 90, inodes_percent: 0 },
    { mount: '/c', used_percent: 0, inodes_percent: 0 },
  ]

  const mounts = (list: DiskItem[]) => list.map((item) => item.mount)

  it('按挂载点升序，返回新数组且不修改入参', () => {
    const before = [...items]
    expect(mounts(sortDisks(items, 'mount'))).toEqual(['/a', '/b', '/c', '/z'])
    expect(items).toEqual(before)
  })

  it('按使用率降序：真实的 0 在 NULL 之前，NULL 排最后', () => {
    expect(mounts(sortDisks(items, 'usage'))).toEqual(['/b', '/a', '/c', '/z'])
  })

  it('按 inode 使用率降序：NULL 排最后，不当成 0', () => {
    // /z 50 > /b 0（真实 0）> /c 0（并列按挂载点）> /a null。
    expect(mounts(sortDisks(items, 'inode'))).toEqual(['/z', '/b', '/c', '/a'])
  })

  it('全部未知时退回挂载点顺序，比较函数自身可复用', () => {
    const unknown: DiskItem[] = [
      { mount: '/y', used_percent: null },
      { mount: '/x', used_percent: null },
    ]
    expect(mounts(sortDisks(unknown, 'usage'))).toEqual(['/x', '/y'])
    expect(compareDisks(unknown[0], unknown[1], 'usage')).toBeGreaterThan(0)
    expect(sortDisks(null, 'usage')).toEqual([])
  })

  it('normalizeSort 只接受三个合法值', () => {
    expect(normalizeSort('usage')).toBe('usage')
    expect(normalizeSort('inode')).toBe('inode')
    expect(normalizeSort('mount')).toBe('mount')
    expect(normalizeSort('size')).toBe('mount')
    expect(normalizeSort(undefined)).toBe('mount')
    expect(DISK_SORTS.map((s) => s.id)).toEqual(['mount', 'usage', 'inode'])
  })
})

describe('磁盘过滤', () => {
  const items: DiskItem[] = [
    { mount: '/', read_only: false, removable: false },
    { mount: '/mnt/usb', read_only: true, removable: true },
    { mount: '/unknown', read_only: null, removable: false },
  ]
  const mounts = (list: DiskItem[]) => list.map((item) => item.mount)

  it('全部 / 只读 / 可移动；null 的只读状态不算只读', () => {
    expect(mounts(filterDisks(items, 'all'))).toEqual(['/', '/mnt/usb', '/unknown'])
    expect(mounts(filterDisks(items, 'read_only'))).toEqual(['/mnt/usb'])
    expect(mounts(filterDisks(items, 'removable'))).toEqual(['/mnt/usb'])
    expect(matchesDiskFilter(items[2], 'read_only')).toBe(false)
    expect(filterDisks(null, 'read_only')).toEqual([])
    expect(filterDisks(items, 'all')).not.toBe(items)
    expect(DISK_FILTERS.map((f) => f.id)).toEqual(['all', 'read_only', 'removable'])
  })

  it('normalizeFilter 只接受三个合法值', () => {
    expect(normalizeFilter('read_only')).toBe('read_only')
    expect(normalizeFilter('removable')).toBe('removable')
    expect(normalizeFilter('all')).toBe('all')
    expect(normalizeFilter('pseudo')).toBe('all')
    expect(normalizeFilter(null)).toBe('all')
  })

  it('挂载点总数缺失时回落到 items 长度', () => {
    expect(totalMounts({ mounts: 5, items: [] })).toBe(5)
    expect(totalMounts({ items: [items[0], items[1]] })).toBe(2)
    expect(totalMounts(null)).toBe(0)
  })
})

describe('磁盘挂载管理', () => {
  it('保护路径：精确与子路径拒绝，前缀相似的普通目录放行', () => {
    expect(DISK_PROTECTED_MOUNTS).toContain('/')
    for (const path of ['/', '/boot', '/boot/efi', '/etc', '/etc/nginx', '/usr/local', '/var/lib', '/proc/1', '/sys', '/dev', '/run']) {
      expect(isProtectedMount(path), path).toBe(true)
    }
    for (const path of ['/mnt/data', '/bootcamp', '/etcetera', '/variable', '/home/uploads', '']) {
      expect(isProtectedMount(path), path).toBe(false)
    }
    expect(mountActionBlockedReason({ mount: '/' })).toContain('受保护')
    expect(mountActionBlockedReason({ mount: '/mnt/data' })).toBe('')
    expect(mountActionBlockedReason({ mount: '/boot/grub' })).toContain('受保护')
  })

  it('设备标签、状态与默认挂载点', () => {
    expect(blockDeviceTypeLabel('part')).toBe('分区')
    expect(blockDeviceTypeLabel('lvm')).toBe('LVM 卷')
    expect(blockDeviceTypeLabel('crypt')).toBe('加密卷')
    expect(blockDeviceTypeLabel('loop')).toBe('块设备')
    expect(diskDeviceStatusLabel({ mountpoint: '' })).toBe('未挂载')
    expect(diskDeviceStatusLabel({ mountpoint: '/mnt/data' })).toBe('已挂载')
    expect(defaultMountTarget({ name: 'sdb1' })).toBe('/mnt/sdb1')
    expect(defaultMountTarget({})).toBe('/mnt/data')
  })

  it('未挂载设备过滤：空 mountpoint 才显示，按名称排序且不改入参', () => {
    const devices: DiskDevice[] = [
      { name: 'sdc1', path: '/dev/sdc1', mountpoint: '/srv/data' },
      { name: 'sdb1', path: '/dev/sdb1', mountpoint: '' },
      { name: 'sda2', path: '/dev/sda2' },
    ]
    expect(filterUnmountedDevices(devices).map((d) => d.name)).toEqual(['sda2', 'sdb1'])
    expect(devices[0].name).toBe('sdc1')
    expect(filterUnmountedDevices(null)).toEqual([])
  })

  it('挂载参数使用安全默认值，布尔值转字符串', () => {
    expect(
      diskMountParams('/dev/sdb1', { target: ' /mnt/data ', fstype: '', options: '', persist: true }),
    ).toEqual({
      device: '/dev/sdb1',
      target: '/mnt/data',
      fstype: 'auto',
      options: 'defaults,nofail',
      persist: 'true',
    })
    expect(diskMountParams({ path: '/dev/sdc1' }, { target: '/mnt/x', persist: false })).toMatchObject({
      device: '/dev/sdc1',
      persist: 'false',
    })
    expect(diskUnmountParams('/mnt/data', true)).toEqual({ target: '/mnt/data', remove_fstab: 'true' })
    expect(diskUnmountParams('/mnt/data', false)).toEqual({ target: '/mnt/data', remove_fstab: 'false' })
    expect(
      diskRemountParams('/dev/sdb1', {
        oldTarget: '/mnt/old',
        target: '/mnt/new',
        fstype: 'xfs',
        options: 'defaults,nofail',
        persist: true,
      }),
    ).toEqual({
      device: '/dev/sdb1',
      old_target: '/mnt/old',
      new_target: '/mnt/new',
      fstype: 'xfs',
      options: 'defaults,nofail',
      persist: 'true',
    })
  })
})
