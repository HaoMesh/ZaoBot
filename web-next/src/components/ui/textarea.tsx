/* shadcn Textarea（radix-nova 源码，2026-11-21）。
 *
 * 来源：`npx shadcn@latest view @shadcn/textarea`。CLI `add` 在 registry 的
 * 依赖检查阶段请求安装 `cn` 包，被本机 npm 11 的 EALLOWSCRIPTS 拦下（项目红线
 * 不允许改 .npmrc / 跑安装脚本），因此按 skill 允许的「手写并注明」落地：
 * 唯一的改动是把 registry 的 `cn`（新包）换成仓库里的 `@/lib/utils`。 */

import * as React from "react"
import { cn } from "@/lib/utils"

function Textarea({ className, ...props }: React.ComponentProps<"textarea">) {
  return (
    <textarea
      data-slot="textarea"
      className={cn(
        "field-sizing-content flex min-h-16 w-full rounded-md border border-input bg-transparent px-2.5 py-2 text-sm transition-colors outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:bg-input/50 disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20 dark:bg-input/30 dark:disabled:bg-input/80 dark:aria-invalid:border-destructive/50 dark:aria-invalid:ring-destructive/40",
        className
      )}
      {...props}
    />
  )
}

export { Textarea }