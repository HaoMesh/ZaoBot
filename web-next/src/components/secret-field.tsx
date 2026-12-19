/* 敏感参数输入（F-08a）。
 *
 * 三条硬约束：
 * 1. 浏览器不记忆：autoComplete="new-password"（Chrome 不会填入已存口令；
 *    `off` 在密码框上并不可靠）。
 * 2. 不回显历史值：初值由 PlaybookRunDialog 置空，执行结束/重新打开都清空；
 *    这里只渲染当前输入。
 * 3. 不进报告：值只在提交请求里存在；界面、复制报告、摘要都显示 <redacted>。 */

import { Input } from '@/components/ui/input'
import { cn } from '@/lib/utils'

export interface SecretFieldProps {
  id: string
  value: string
  onChange: (value: string) => void
  disabled?: boolean
  invalid?: boolean
  placeholder?: string
  autoFocus?: boolean
  describedBy?: string
  className?: string
}

export function SecretField({
  id,
  value,
  onChange,
  disabled = false,
  invalid = false,
  placeholder,
  autoFocus = false,
  describedBy,
  className,
}: SecretFieldProps) {
  return (
    <Input
      id={id}
      type="password"
      className={cn('mono', className)}
      autoComplete="new-password"
      autoCorrect="off"
      autoCapitalize="off"
      spellCheck={false}
      value={value}
      disabled={disabled}
      aria-invalid={invalid || undefined}
      aria-describedby={describedBy}
      placeholder={placeholder}
      autoFocus={autoFocus}
      onChange={(event) => onChange(event.target.value)}
    />
  )
}