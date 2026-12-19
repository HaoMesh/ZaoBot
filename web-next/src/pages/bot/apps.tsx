/* 应用：预设、技能与连接器（MCP）集中在一个页面，用标签切换。
 *
 * 标签写入 ?tab=，非法值回落 presets。切换时保留其他查询参数。 */

import { useEffect } from 'react'
import { useSearchParams } from 'react-router'
import {
  LayoutGridIcon,
  MonitorIcon,
  PlugIcon,
  SlidersHorizontalIcon,
  SparklesIcon,
} from 'lucide-react'
import { PageHeader } from '@/components/page-header'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { PresetsPanel } from './presets'
import { SkillsPanel } from './skills'
import { ConnectorsPanel } from './connectors'
import { ComputerPanel } from './computer'

const APP_TABS = [
  { value: 'presets', label: '预设', icon: SlidersHorizontalIcon },
  { value: 'skills', label: '技能', icon: SparklesIcon },
  { value: 'connectors', label: '连接器', icon: PlugIcon },
  { value: 'computer', label: '云电脑', icon: MonitorIcon },
] as const

export type AppTab = (typeof APP_TABS)[number]['value']

export function appTabOf(value: string | null | undefined): AppTab {
  return APP_TABS.find((tab) => tab.value === value)?.value ?? 'presets'
}

export function BotAppsPage() {
  const [searchParams, setSearchParams] = useSearchParams()
  const tab = appTabOf(searchParams.get('tab'))

  useEffect(() => {
    document.title = '应用 · ZaoBot'
  }, [])

  /* 所有标签都写进 ?tab=（包括默认的 presets），其他参数原样保留。 */
  function selectTab(next: string) {
    const normalized = appTabOf(next)
    setSearchParams((params) => {
      const updated = new URLSearchParams(params)
      updated.set('tab', normalized)
      return updated
    }, { replace: true })
  }

  return (
    <div className="flex min-w-0 flex-col gap-4">
      <PageHeader
        title="应用"
        icon={LayoutGridIcon}
        description="预设、技能、连接器与云电脑集中在这里管理。预设是指令模板，技能是当前启用的能力，连接器通过 MCP 接入外部工具；云电脑是隔离的虚拟桌面，浏览器在其中运行。"
      />
      <Tabs value={tab} onValueChange={selectTab}>
        <TabsList className="w-full sm:w-fit">
          {APP_TABS.map(({ value, label, icon: Icon }) => (
            <TabsTrigger key={value} value={value}>
              <Icon aria-hidden="true" />
              {label}
            </TabsTrigger>
          ))}
        </TabsList>
        <TabsContent value="presets"><PresetsPanel /></TabsContent>
        <TabsContent value="skills"><SkillsPanel /></TabsContent>
        <TabsContent value="connectors"><ConnectorsPanel /></TabsContent>
        <TabsContent value="computer"><ComputerPanel /></TabsContent>
      </Tabs>
    </div>
  )
}
