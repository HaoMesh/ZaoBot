/* 设置字段（F-09）：面板与 Bot 共用。
 *
 * 后端 kind 决定控件：int → 数字输入（min/max）、bool → 开关、choice → 下拉、
 * text → 输入框（max_len）。标签带单位，help 与范围写在字段下方；
 * is_default 的项标「默认」；错误停在字段上（data-invalid + FieldError）。 */

import { Badge } from '@/components/ui/badge'
import { Field, FieldDescription, FieldError, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Switch } from '@/components/ui/switch'
import {
  choicesOf,
  fieldHelp,
  fieldLabel,
  rangeText,
  type SettingItem,
} from '@/lib/settings'

export const SELECT_CLASS = 'w-full max-[959px]:h-10'

export function settingId(item: Pick<SettingItem, 'key'>): string {
  return 'setting-' + item.key.replace(/[^A-Za-z0-9_-]+/g, '-')
}

export function SettingsField({
  item,
  value,
  error,
  disabled,
  onChange,
}: {
  item: SettingItem
  value: string
  error?: string
  disabled?: boolean
  onChange: (value: string) => void
}) {
  const id = settingId(item)
  const label = fieldLabel(item)
  const help = fieldHelp(item)
  const invalid = Boolean(error)
  const control = (() => {
    if (item.kind === 'bool') {
      return (
        <div className="flex items-center gap-2">
          <Switch
            id={id}
            checked={value === 'true'}
            disabled={disabled}
            aria-invalid={invalid || undefined}
            aria-label={label}
            onCheckedChange={(checked) => onChange(checked ? 'true' : 'false')}
          />
          <span className="text-sm text-ink-2">{value === 'true' ? '开启' : '关闭'}</span>
        </div>
      )
    }
    if (item.kind === 'choice') {
      return (
        <NativeSelect
          id={id}
          className={SELECT_CLASS}
          value={value}
          disabled={disabled}
          aria-invalid={invalid || undefined}
          onChange={(event) => onChange(event.target.value)}
        >
          {choicesOf(item).map((option) => (
            <option key={option.value} value={option.value}>{option.label}</option>
          ))}
        </NativeSelect>
      )
    }
    if (item.kind === 'int') {
      return (
        <Input
          id={id}
          type="number"
          className="num max-w-[180px]"
          value={value}
          disabled={disabled}
          aria-invalid={invalid || undefined}
          min={item.min === null || item.min === undefined ? undefined : item.min}
          max={item.max === null || item.max === undefined ? undefined : item.max}
          step={1}
          onChange={(event) => onChange(event.target.value)}
        />
      )
    }
    return (
      <Input
        id={id}
        value={value}
        disabled={disabled}
        autoComplete="off"
        aria-invalid={invalid || undefined}
        maxLength={item.max_len === null || item.max_len === undefined ? undefined : item.max_len}
        onChange={(event) => onChange(event.target.value)}
      />
    )
  })()

  return (
    <Field data-key={item.key} data-invalid={invalid || undefined}>
      <div className="flex flex-wrap items-center gap-2">
        <FieldLabel htmlFor={item.kind === 'bool' ? undefined : id}>{label}</FieldLabel>
        {item.is_default ? <Badge variant="neutral">默认</Badge> : null}
        {item.kind === 'int' && rangeText(item) ? (
          <span className="text-xs text-ink-3">{rangeText(item)}</span>
        ) : null}
      </div>
      {control}
      {help && fieldHelp(item) !== rangeText(item) ? <FieldDescription>{help}</FieldDescription> : null}
      {error ? <FieldError>{error}</FieldError> : null}
    </Field>
  )
}