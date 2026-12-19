/* AI Elements 风格的工具行：连接器抽屉与云电脑详情共用。
 *
 * 基于 shadcn Item 原语组合，不伪造调用结果或 schema；只有连接器后端实际
 * 返回的 name / description / read_only / allowed。Switch 的 aria-label 与
 * 风险文案是现有行为的契约，页面与测试都依赖它们。 */

import * as React from "react"
import {
  CircleHelpIcon,
  Loader2Icon,
  LockIcon,
  PencilIcon,
  type LucideIcon,
} from "lucide-react"

import { Badge } from "@/components/ui/badge"
import {
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemMedia,
  ItemTitle,
} from "@/components/ui/item"
import { Switch } from "@/components/ui/switch"
import { cn } from "@/lib/utils"

type ToolRisk = "read-only" | "write" | "unknown"

const RISK: Record<
  ToolRisk,
  {
    label: string
    variant: "muted" | "warn"
    icon: LucideIcon
    tone: string
  }
> = {
  "read-only": {
    label: "只读",
    variant: "muted",
    icon: LockIcon,
    tone: "text-ink-3",
  },
  write: {
    label: "可写入",
    variant: "warn",
    icon: PencilIcon,
    tone: "text-warn",
  },
  unknown: {
    label: "未知风险",
    variant: "muted",
    icon: CircleHelpIcon,
    tone: "text-ink-3",
  },
}

function riskOf(readOnly: boolean | null): ToolRisk {
  if (readOnly === true) return "read-only"
  if (readOnly === false) return "write"
  return "unknown"
}

export interface ToolRowProps
  extends Omit<React.ComponentProps<"li">, "children" | "onChange"> {
  /** 工具名（后端返回值，原样展示）。 */
  name: string
  /** 工具描述（后端返回值，可为空）。 */
  description?: string | null
  /** true=只读，false=可写入，null=后端未声明风险。 */
  read_only: boolean | null
  /** 是否已加入 allowlist。 */
  allowed: boolean
  /** 本次切换请求进行中：禁用开关并显示加载态。 */
  busy?: boolean
  /** 上游不可用（例如连接器未连接）时禁用开关。 */
  disabled?: boolean
  onAllowedChange: (allowed: boolean) => void
  /** 额外的说明行（不替代可写入/未知风险的批准提示）。 */
  note?: React.ReactNode
}

/** 单个工具行。外层必须是 `<li>`，可直接放进带分隔线的 `<ul>`。 */
export function ToolRow({
  name,
  description,
  read_only,
  allowed,
  busy = false,
  disabled = false,
  onAllowedChange,
  note,
  className,
  ...props
}: ToolRowProps) {
  const risk = riskOf(read_only)
  const { label, variant, icon: RiskIcon, tone } = RISK[risk]

  return (
    <Item
      asChild
      size="sm"
      data-tool-name={name}
      data-risk={risk}
      data-allowed={allowed ? "true" : "false"}
      data-busy={busy ? "true" : undefined}
      aria-busy={busy || undefined}
      className={cn("min-w-0 items-start gap-3 rounded-none px-3 py-2.5", className)}
    >
      <li {...props}>
        <ItemMedia
          variant="icon"
          aria-hidden="true"
          className={cn("mt-0.5 self-start", tone)}
        >
          <RiskIcon />
        </ItemMedia>
        <ItemContent className="min-w-0 gap-1">
          <ItemTitle className="line-clamp-none w-full max-w-full flex-wrap">
            <span className="mono min-w-0 break-all text-xs font-normal text-foreground">
              {name}
            </span>
            <Badge variant={variant}>{label}</Badge>
          </ItemTitle>
          <ItemDescription className="line-clamp-2 text-sm text-ink-2">
            {description}
          </ItemDescription>
          {read_only !== true ? (
            <p className="text-xs leading-relaxed text-ink-3">
              可写入/未知风险工具每次调用都需要在对话里批准
            </p>
          ) : null}
          {note ? (
            <div className="text-xs leading-relaxed text-ink-3">{note}</div>
          ) : null}
        </ItemContent>
        <ItemActions className="shrink-0 self-start pt-0.5">
          {busy ? (
            <Loader2Icon
              className="size-3.5 animate-spin text-ink-3"
              aria-hidden="true"
            />
          ) : null}
          <Switch
            checked={allowed}
            disabled={disabled || busy}
            aria-label={`允许工具 ${name}`}
            onCheckedChange={(checked) => onAllowedChange(checked === true)}
          />
        </ItemActions>
      </li>
    </Item>
  )
}
