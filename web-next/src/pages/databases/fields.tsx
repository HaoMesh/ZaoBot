/* 数据库页共用的小控件：口令输入沿用「遮盖 + 不记忆」的纪律。 */

import { Input } from '@/components/ui/input'
import { cn } from '@/lib/utils'

export interface DbPasswordInputProps {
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

/**
 * 连接口令 / 建用户口令的输入框。
 * type=password + autoComplete=off（任务书要求；SecretField 用的是
 * new-password，语义更准，但连接表单按约定用 off）。
 */
export function DbPasswordInput({
  id,
  value,
  onChange,
  disabled = false,
  invalid = false,
  placeholder,
  autoFocus = false,
  describedBy,
  className,
}: DbPasswordInputProps) {
  return (
    <Input
      id={id}
      type="password"
      className={cn('mono', className)}
      autoComplete="off"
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