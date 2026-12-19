/* 网站页 v2：类型页签 / 列表 / 详情（/sites/:domain 或 /sites?domain=）/ 新建与编辑 / 导入 / 启停删。
 *
 * 页签只是按 kind 过滤（ADR-024 §2.1）；本期 PHP、反向代理、HTML 可用，其余显示
 * 「尚未上线」。新建走 site_create（同名建站会被写盘层拒绝），编辑一律走 site_apply
 * ——覆盖已存在的配置并保留备份。
 *
 * 数据层在 lib/sites.ts；所有写操作走 services.runs（lib/runs.ts）。
 * 启停不预演；删除手打域名；未纳管时写按钮 disabled 并给同一句原因。 */

import { useCallback, useEffect, useRef, useState } from 'react'
import { useNavigate, useParams, useSearchParams } from 'react-router'
import { useQueryClient } from '@tanstack/react-query'
import { useConfirm } from '@/components/confirm-dialog'
import { RunReportDialog } from '@/components/run-report-dialog'
import { failureText, type RunRecord } from '@/lib/runs'
import { toast } from '@/lib/toast'
import { useServices } from '@/lib/services'
import { useCerts } from '@/lib/certs'
import {
  LIST_FAILED,
  applyBaseSpec,
  databaseSubmission,
  dbNameFromDomain,
  editorForCreate,
  editorForEdit,
  errorText,
  normalizeSiteType,
  parsePanelMeta,
  prepareSubmission,
  takeProxyPrefill,
  useContainerNames,
  usePhpVersions,
  useSiteDetail,
  useSitesList,
  writeReason,
  type EditorState,
  type ImportPreview,
  type Site,
  type SslLookupState,
} from '@/lib/sites'
import { SiteDialog } from './site-dialog'
import { ImportDialog } from './import-dialog'
import { SitesListView } from './list'
import { SiteDetailView } from './detail'
import { CertsView } from './certs'
import { HostSitesView } from './host'
import { useSnippets } from '@/lib/site-ext'
import type { SiteBusy } from './actions'

export function SitesPage() {
  const { runs, api } = useServices()
  const { domain: routeDomain } = useParams<{ domain?: string }>()
  const [searchParams] = useSearchParams()
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  const { confirm, dialog: confirmDialog } = useConfirm()

  const domain = routeDomain || searchParams.get('domain') || null
  const rawType = searchParams.get('type')
  const type = normalizeSiteType(rawType)
  const certsView = !domain && searchParams.get('view') === 'certs'
  /* 宿主站点视图（工具型放开）：?view=host。与证书库一样是列表页的并列视图。 */
  const hostView = !domain && searchParams.get('view') === 'host'
  /* F-19：列表页只查一次证书库，逐行匹配；详情/证书库/宿主站点视图不重复拉。 */
  const listView = !domain && !certsView && !hostView
  const certs = useCerts(listView)
  const certItems = certs.data && Array.isArray(certs.data.items) ? certs.data.items : null
  const certsState: SslLookupState = certItems ? 'ready' : certs.isError ? 'error' : 'loading'
  const list = useSitesList()
  const detail = useSiteDetail(domain)
  const reason = writeReason({ error: list.error, data: list.data })
  const root = list.data?.root || ''

  const [editor, setEditor] = useState<EditorState | null>(null)
  const [importOpen, setImportOpen] = useState(false)
  const [busy, setBusy] = useState<SiteBusy | null>(null)
  const busyRef = useRef<SiteBusy | null>(null)
  const [runReport, setRunReport] = useState<RunRecord | null>(null)

  const phpVersions = usePhpVersions(Boolean(editor && editor.kind === 'php'))
  /* 概览编辑表单的片段多选：数据来自 GET /api/snippets；对话框关了就不请求。 */
  const snippets = useSnippets(Boolean(editor))
  const items = list.data && Array.isArray(list.data.items) ? list.data.items : []
  const hasDockerRows = items.some(
    (site) => site && site.origin === 'docker' && site.container && site.container.name,
  )
  const containers = useContainerNames(hasDockerRows)
  const containerNames = containers.data
    ? new Set((containers.data.items || []).map((item) => item && item.name).filter(Boolean) as string[])
    : null

  useEffect(() => {
    const title = domain
      ? domain + ' · 网站 · ZaoBot'
      : certsView
        ? '证书库 · ZaoBot'
        : hostView
          ? '宿主站点 · ZaoBot'
          : '网站 · ZaoBot'
    /* App 的标题 effect 在本页 effect 之后运行；微任务把它覆盖回具体域名。 */
    queueMicrotask(() => {
      document.title = title
    })
  }, [domain, certsView, hostView])

  /* 非法 ?type= 回落 PHP，并把地址改成回落后的值（static 不是页签，也归 HTML）。 */
  useEffect(() => {
    if (domain || hostView) return
    const raw = rawType == null ? '' : String(rawType).toLowerCase()
    if (!raw) return
    if (raw !== type) navigate('/sites?type=' + type, { replace: true })
  }, [domain, hostView, rawType, type, navigate])

  /* F-12：从容器行过来时消费预填并打开反向代理新建对话框。 */
  const createParam = searchParams.get('create')
  useEffect(() => {
    if (domain || createParam !== 'proxy') return
    const prefill = takeProxyPrefill()
    if (prefill) setEditor(editorForCreate('proxy', prefill))
    navigate('/sites?type=proxy', { replace: true })
  }, [domain, createParam, navigate])

  /* PHP 版本探测回来后，新建 PHP 站点默认选第一个已检测到的版本（不编造版本）。 */
  const detected = phpVersions.data?.versions || []
  useEffect(() => {
    if (!editor || editor.mode !== 'create' || editor.kind !== 'php' || editor.phpVersion) return
    const first = detected[0]
    if (!first) return
    setEditor((current) =>
      current && current.mode === 'create' && current.kind === 'php' && !current.phpVersion
        ? { ...current, phpVersion: first.version, phpSocket: first.socket || '' }
        : current,
    )
  }, [editor, detected])

  function startBusy(next: SiteBusy) {
    busyRef.current = next
    setBusy(next)
  }

  function endBusy(key: string) {
    if (busyRef.current && busyRef.current.key === key) {
      busyRef.current = null
      setBusy(null)
    }
  }

  async function refreshAfterWrite(site: Site | null) {
    const tasks: Array<Promise<unknown>> = [
      queryClient.invalidateQueries({ queryKey: ['sites', 'list'], refetchType: 'all' }),
      /* 站点规格里的 snippets 改了，片段页签的 used_by 要跟着变。 */
      queryClient.invalidateQueries({ queryKey: ['snippets'] }),
    ]
    if (site && domain === site.domain) {
      tasks.push(queryClient.invalidateQueries({ queryKey: ['sites', 'detail', domain], refetchType: 'all' }))
      tasks.push(queryClient.invalidateQueries({ queryKey: ['sites', 'preview', domain], refetchType: 'all' }))
    }
    await Promise.allSettled(tasks)
  }

  /* ---------- 新建 / 编辑 ---------- */

  function openCreate() {
    if (reason) return
    const next = editorForCreate(type === 'static' ? 'html' : type)
    if (type === 'php') {
      const first = detected[0]
      if (first) {
        next.phpVersion = first.version
        next.phpSocket = first.socket || ''
      }
    }
    setEditor(next)
  }

  async function openEdit(site: Site) {
    if (reason || !site) return
    const initial = editorForEdit(site)
    if (!site.config_path) {
      /* 没有配置文件路径：当作外部配置，只读。 */
      setEditor(applyBaseSpec(initial, null, true))
      return
    }
    setEditor(initial)
    try {
      /* site_apply 覆盖整份规格。send_host、自定义 socket、别名、https 占位等字段不在
       * 列表接口里，必须先读一遍现有配置，否则一次编辑会把它们悄悄抹掉。 */
      const preview = await api.get<ImportPreview>('/sites/import/preview', {
        query: { source: String(site.config_path) },
      })
      const spec = parsePanelMeta(preview && preview.content)
      setEditor((current) =>
        current && current.mode === 'edit' && current.site && current.site.domain === site.domain
          ? applyBaseSpec(current, spec, spec === null)
          : current,
      )
    } catch (caught) {
      setEditor((current) =>
        current && current.mode === 'edit' && current.site && current.site.domain === site.domain
          ? {
              ...current,
              phase: null,
              /* 读取失败不是外部站：仍然保留可重试/可保存的普通编辑状态。 */
              external: false,
              specError: '读取现有配置失败，未改动系统。' + errorText(caught),
            }
          : current,
      )
    }
  }

  function updateEditor(patch: Partial<EditorState>) {
    setEditor((current) => {
      if (!current || current.phase || current.external) return current
      const next = { ...current, ...patch }
      /* 新建时根目录跟着域名走，直到用户自己改过它。 */
      if (current.mode === 'create' && patch.domain !== undefined) {
        const wasAuto = current.root === (current.domain ? '/var/www/' + current.domain : '')
        if (wasAuto) next.root = patch.domain ? '/var/www/' + patch.domain : ''
        /* F-20：库名同样默认跟着域名走，直到用户自己改过它。 */
        if (patch.databaseName === undefined && next.databaseName === dbNameFromDomain(current.domain)) {
          next.databaseName = dbNameFromDomain(patch.domain)
        }
      }
      /* 换 PHP 版本 = 换 socket；socket 来自探测结果，不从版本号推导。 */
      if (patch.phpVersion !== undefined) {
        const found = detected.find((item) => item.version === patch.phpVersion)
        next.phpSocket = found ? found.socket || '' : ''
      }
      return next
    })
  }

  function closeEditor() {
    setEditor((current) => (current && current.phase && current.phase !== 'load' ? current : null))
  }

  async function submitEditor() {
    const current = editor
    if (!current || current.phase) return
    /* 双保险：外部配置的表单是只读的，即使按钮被程序化点击也不发预演。 */
    if (current.external) return
    if (current.specError) return
    const editing = current.mode === 'edit'
    const { errors, params, playbook } = prepareSubmission(current, root)

    if (Object.keys(errors).length) {
      setEditor({ ...current, errors, error: null })
      return
    }
    if (!params) {
      setEditor({ ...current, errors: {}, error: LIST_FAILED })
      return
    }

    setEditor({ ...current, errors: {}, error: null, phase: editing ? 'dry' : 'create' })
    try {
      const result = await runs.dryThenRun(playbook, params, { timeoutMs: 300_000 })
      if (!result.ok) {
        const prefix = result.stage === 'dry' ? '预演没有通过，未改动系统。' : '执行失败。'
        setEditor((value) => (value ? { ...value, phase: null, error: prefix + failureText(result.run) } : value))
        return
      }

      /* F-20：站点已经创建成功，先关编辑器；之后建库失败也不回滚站点。 */
      const database = databaseSubmission(current)
      setEditor(null)

      if (editing) {
        toast.success('站点已更新')
        setRunReport(result.run)
        await refreshAfterWrite(current.site)
        return
      }

      /* 选择器被改坏（正常提交已被 prepareSubmission 拦下）：站点已存在，只报建库失败。 */
      if (database.error) {
        setRunReport(result.run)
        await refreshAfterWrite(null)
        toast.error('站点已创建，但数据库创建失败；可到数据库页重试')
        return
      }

      const request = database.request
      if (!request) {
        if (current.kind === 'proxy') {
          toast.success(
            current.fromContainer ? '已加入 网站 → 反向代理' : '站点已创建',
            { label: '去反向代理', to: '/sites?type=proxy' },
          )
        } else {
          toast.success('站点已创建')
        }
        setRunReport(result.run)
        await refreshAfterWrite(null)
        return
      }

      /* 站点失败时上面已经 return，db_create 绝不会先于站点创建发出。
       * 只传 engine/connection/库名（MySQL 附带 charset）；db_create 不收口令。 */
      setRunReport(result.run)
      await refreshAfterWrite(null)
      try {
        const created = await runs.runDirect('db_create', {
          engine: request.engine,
          connection: request.connection,
          database: request.database,
          ...(request.engine === 'mysql' ? { charset: 'utf8mb4' } : {}),
        })
        if (!created.ok) {
          setRunReport(created.run)
          toast.error('站点已创建，但数据库创建失败；可到数据库页重试')
          return
        }
        toast.success('站点与数据库 ' + request.database + ' 已创建')
      } catch {
        /* 网络 / 401 等：站点已经建好，不能谎称整体失败，也不回滚站点。 */
        toast.error('站点已创建，但数据库创建失败；可到数据库页重试')
      }
    } catch (caught) {
      setEditor((value) => (value ? { ...value, phase: null, error: errorText(caught) } : value))
    }
  }

  /* ---------- 启用 / 停用 ---------- */

  async function toggle(site: Site, action: 'enable' | 'disable') {
    if (!site) return
    if (reason) return
    if (busyRef.current) return

    const key = site.domain + ':' + action
    startBusy({ key, domain: site.domain, action })
    const enable = action === 'enable'
    try {
      const result = await runs.runDirect(enable ? 'site_enable' : 'site_disable', {
        domain: site.domain,
        site_root: root,
        nginx_unit: 'nginx',
      })

      if (!result.ok) {
        /* 不刷新：失败时盘面已被引擎回滚，重画只会让人以为状态变了。 */
        toast.error((enable ? '启用 ' : '停用 ') + site.domain + ' 失败：' + failureText(result.run))
        return
      }

      toast.success((enable ? '已启用 ' : '已停用 ') + site.domain)
      setRunReport(result.run)
      await refreshAfterWrite(site)
    } catch (caught) {
      toast.error((enable ? '启用 ' : '停用 ') + site.domain + ' 失败：' + errorText(caught))
    } finally {
      endBusy(key)
    }
  }

  /* ---------- 删除 ---------- */

  async function remove(site: Site, options: { goList?: boolean } = {}) {
    if (!site) return
    if (reason) return
    if (busyRef.current) return

    /* 已启用与未启用走两个剧本：site_delete 的第一步要求 sites-enabled 里
     * 有软链，对只有 sites-available 配置的未启用站点必然失败。未启用的站
     * 从未进入 nginx 的 include 链，删配置不需要也不能顺手 reload。 */
    const enabled = site.enabled === true
    const confirmed = await confirm({
      tone: 'danger',
      title: '删除站点 ' + site.domain,
      body: enabled
        ? '会先停用、重载 nginx，然后删除配置文件。日志保留——站删掉之后还能查它为什么 502。'
        : '站点未启用，直接删除配置文件，不会 reload nginx；日志保留。',
      confirmLabel: '删除',
      requireText: site.domain,
    })
    if (!confirmed) return

    const key = site.domain + ':delete'
    startBusy({ key, domain: site.domain, action: 'delete' })
    try {
      /* 未启用时只传 domain / site_root：不 reload，就没有 nginx_unit 可传。 */
      const result = await runs.runDirect(enabled ? 'site_delete' : 'site_delete_disabled', {
        domain: site.domain,
        site_root: root,
      })
      if (!result.ok) {
        toast.error('删除失败，站点可能还在。' + failureText(result.run))
        return
      }

      toast.success('站点已删除')
      setRunReport(result.run)
      /* 详情查询不再重取：站点已经没了，重取只会制造一次预期内的 404。 */
      await queryClient.invalidateQueries({ queryKey: ['sites', 'list'], refetchType: 'all' })
      if (options.goList || domain === site.domain) navigate('/sites?type=' + type)
    } catch (caught) {
      toast.error('删除失败，站点可能还在。' + errorText(caught))
    } finally {
      endBusy(key)
    }
  }

  /* ---------- 导入 ---------- */

  function openImport() {
    if (importOpen || reason) return
    setImportOpen(true)
  }

  const imported = useCallback(
    async (name: string, run: RunRecord | null) => {
      setImportOpen(false)
      toast.success('已导入 ' + name + '（未启用）')
      if (run) setRunReport(run)
      await queryClient.invalidateQueries({ queryKey: ['sites', 'list'], refetchType: 'all' })
    },
    [queryClient],
  )

  const goEnv = useCallback(() => navigate('/env'), [navigate])
  const refresh = useCallback(() => {
    void list.refetch()
  }, [list])

  const onTypeChange = useCallback(
    (value: string) => {
      const next = normalizeSiteType(value)
      if (next === type) return
      navigate('/sites?type=' + next)
    },
    [navigate, type],
  )

  return (
    <>
      {domain ? (
        <SiteDetailView
          domain={domain}
          detail={detail}
          list={list}
          reason={reason}
          busy={busy}
          onGoEnv={goEnv}
          onEnable={(site) => void toggle(site, 'enable')}
          onDisable={(site) => void toggle(site, 'disable')}
          onEdit={(site) => void openEdit(site)}
          onRemove={(site) => void remove(site, { goList: true })}
          onReport={setRunReport}
        />
      ) : certsView ? (
        <CertsView onBack={() => navigate('/sites')} />
      ) : hostView ? (
        <HostSitesView onBack={() => navigate('/sites')} />
      ) : (
        <SitesListView
          type={type}
          query={list}
          certs={certItems}
          certsState={certsState}
          reason={reason}
          busy={busy}
          containerNames={containerNames}
          containersLoading={containers.isPending && hasDockerRows}
          onCreate={openCreate}
          onTypeChange={onTypeChange}
          onImport={openImport}
          onRefresh={refresh}
          onGoEnv={goEnv}
          onCerts={() => navigate('/sites?view=certs')}
          onEnable={(site) => void toggle(site, 'enable')}
          onDisable={(site) => void toggle(site, 'disable')}
          onEdit={(site) => void openEdit(site)}
          onRemove={(site) => void remove(site)}
        />
      )}

      <SiteDialog
        editor={editor}
        phpVersions={phpVersions.data}
        phpVersionsLoading={phpVersions.isPending && phpVersions.fetchStatus !== 'idle'}
        phpVersionsError={phpVersions.error}
        onRetryPhpVersions={() => void phpVersions.refetch()}
        snippets={snippets.data?.items}
        snippetsLoading={snippets.isPending && snippets.fetchStatus !== 'idle'}
        snippetsError={snippets.error}
        onUpdate={updateEditor}
        onClose={closeEditor}
        onSubmit={() => void submitEditor()}
      />

      {importOpen ? (
        <ImportDialog
          open
          listRoot={root}
          onClose={() => setImportOpen(false)}
          onImported={(name, run) => void imported(name, run)}
        />
      ) : null}

      <RunReportDialog run={runReport} onClose={() => setRunReport(null)} />
      {confirmDialog}
    </>
  )
}