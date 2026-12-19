/* 技能：当前版本真实启用的能力清单，嵌在「应用」页的技能标签里。
 *
 * 卡片状态只反映已实现的能力；规划项不显示假开关。 */

import {
  ArrowRightIcon,
  Globe2Icon,
  MicIcon,
  MonitorIcon,
  PlugIcon,
  SlidersHorizontalIcon,
  SparklesIcon,
  TimerIcon,
  Volume2Icon,
  WrenchIcon,
  type LucideIcon,
} from 'lucide-react'
import { Link } from 'react-router'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'

interface SkillCardProps {
  title: string
  status: 'ready' | 'planned'
  description: string
  icon: LucideIcon
  to?: string
  action?: string
}

function SkillCard({ title, status, description, icon: Icon, to, action }: SkillCardProps) {
  return (
    <li className="flex min-w-0 flex-col gap-3 rounded-xl border border-border bg-card p-4 shadow-xs">
      <div className="flex min-w-0 items-start justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2.5">
          <span className={status === 'ready' ? 'grid size-9 shrink-0 place-items-center rounded-lg bg-primary/10 text-primary' : 'grid size-9 shrink-0 place-items-center rounded-lg bg-muted text-ink-3'}>
            <Icon className="size-4" aria-hidden="true" />
          </span>
          <h2 className="text-sm font-semibold">{title}</h2>
        </div>
        <Badge variant={status === 'ready' ? 'ok' : 'muted'}>{status === 'ready' ? '已启用' : '规划中'}</Badge>
      </div>
      <p className="min-h-[3.25rem] text-sm leading-relaxed text-ink-2">{description}</p>
      {to ? (
        <Link to={to} className="mt-auto inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline">
          {action || '打开'} <ArrowRightIcon className="size-3.5" aria-hidden="true" />
        </Link>
      ) : null}
    </li>
  )
}

const SKILL_CARDS: SkillCardProps[] = [
  {
    title: '语音输入',
    status: 'ready',
    description: '在对话输入框里用麦克风转写文字。语音识别由浏览器提供，可能使用浏览器厂商的语音服务；面板服务器不接收音频。',
    icon: MicIcon,
    to: '/bot',
    action: '去对话使用',
  },
  {
    title: '朗读回答',
    status: 'ready',
    description: '用系统语音朗读助手回答。代码块和表格不朗读；音频由浏览器生成，不经过面板服务器，也不写入会话。',
    icon: Volume2Icon,
    to: '/bot',
    action: '去对话使用',
  },
  {
    title: '固定运维工具',
    status: 'ready',
    description: '只读观测、创建提案与固定剧本。Bot 不能获得任意 shell、任意 SQL 或宿主文件写权限。',
    icon: WrenchIcon,
    to: '/bot?tab=abilities',
    action: '查看工具目录',
  },
  {
    title: '定时任务',
    status: 'ready',
    description: '站点备份与数据库导出的固定计划；到点由系统触发，支持暂停、恢复与执行记录。',
    icon: TimerIcon,
    to: '/timers',
    action: '管理定时任务',
  },
  {
    title: '浏览器（云电脑内）',
    status: 'ready',
    description: '在云电脑桌面内运行浏览器：只访问白名单域名，点击/输入工具每次调用需在对话里批准；工具允许与 Bot 授权在云电脑详情里管理。',
    icon: Globe2Icon,
    to: '/assistants/apps?tab=computer',
    action: '打开云电脑',
  },
  {
    title: '云电脑',
    status: 'ready',
    description: '每用户一台隔离虚拟桌面；启动后浏览器在桌面内运行，点击/输入需逐次审批；支持多台电脑与启停。',
    icon: MonitorIcon,
    to: '/assistants/apps?tab=computer',
    action: '管理云电脑',
  },
  {
    title: '连接器（MCP）',
    status: 'ready',
    description: '通过 MCP 接入外部工具服务。只读工具直接调用；可写入/未知风险工具每次调用需在对话里批准，且需先允许并授权给 Bot。',
    icon: PlugIcon,
    to: '/assistants/apps?tab=connectors',
    action: '管理连接器',
  },
  {
    title: '指令预设',
    status: 'ready',
    description: '把常用管理员指令保存为模板，在 Bot 编辑时载入；只填文本，不改变能力或上限。',
    icon: SlidersHorizontalIcon,
    to: '/assistants/apps?tab=presets',
    action: '管理预设',
  },
  {
    title: '知识库',
    status: 'ready',
    description: '维护全局共用的手写 Markdown 文档，所有 Bot 读取同一份知识库。文档作为不可信上下文注入对话，不会扩大权限；可按篇启用或停用。',
    icon: SparklesIcon,
    to: '/assistants/knowledge',
    action: '管理知识库',
  },
]

export function SkillsPanel() {
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
        <p className="text-sm text-ink-3">技能启用状态来自当前版本的真实实现；规划中的能力不会显示假开关。</p>
        <Button variant="outline" size="sm" asChild>
          <Link to="/bot?tab=abilities">查看工具目录</Link>
        </Button>
      </div>
      <section aria-label="技能列表" className="grid min-w-0 gap-3 md:grid-cols-2 xl:grid-cols-3">
        <ul className="contents">
          {SKILL_CARDS.map((skill) => <SkillCard key={skill.title} {...skill} />)}
        </ul>
      </section>
      <p className="rounded-xl border border-dashed border-border px-4 py-3 text-xs leading-relaxed text-ink-3">
        技能启用状态来自当前版本的真实实现，不是占位开关。每台云电脑是隔离的虚拟桌面（Xvfb + Chromium + noVNC），浏览器在桌面内运行，不共享宿主浏览器；支持多台电脑与按需启停，点击/输入工具仍逐次审批。
      </p>
    </div>
  )
}
