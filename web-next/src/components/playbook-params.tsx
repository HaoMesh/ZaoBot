/* 剧本参数表单（F-08a 起）：按 ParamKind 生成控件。
 *
 * 从通用运行对话框抽出，供定时任务的新建/编辑复用——两个入口的字段语义
 * 必须完全一致：path/int/bool/domain/unit/string/choice、敏感参数永不回显、
 * 后端 400 的参数错误落到同一个 data-param 上。
 *
 * 纪律：敏感参数的初值由调用方用 initialValues() 生成（一律空），本组件
 * 只渲染 SecretField，不读默认值、不读历史值。 */

import { useId } from 'react'
import { Badge } from '@/components/ui/badge'
import {
  Field,
  FieldDescription,
  FieldError,
  FieldLabel,
} from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import { Switch } from '@/components/ui/switch'
import { SecretField } from '@/components/secret-field'
import {
  choiceOptions,
  isSensitiveParam,
  kindOf,
  normalizeDomain,
  paramLabel,
  type PlaybookParam,
} from '@/lib/automation'
import { cn } from '@/lib/utils'

/** 页面筛选等仍在使用的原生 select 统一外观（只接受静态类，符合 CSP）。 */
export const FORM_SELECT_CLASS =
  'h-8 w-full rounded-md border border-input bg-transparent px-2.5 text-sm outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-3 aria-invalid:ring-destructive/20 max-[959px]:h-10 dark:bg-input/30'

export interface PlaybookParamFieldsProps {
  params: PlaybookParam[]
  values: Record<string, string>
  errors: Record<string, string>
  disabled?: boolean
  onChange: (name: string, value: string) => void
}

export function PlaybookParamFields({
  params,
  values,
  errors,
  disabled = false,
  onChange,
}: PlaybookParamFieldsProps) {
  const formId = useId()

  function renderParam(param: PlaybookParam) {
    if (!param || !param.name) return null
    const kind = kindOf(param)
    const id = formId + '-' + param.name
    const value = values[param.name] ?? ''
    const error = errors[param.name]
    const sensitive = isSensitiveParam(param)
    const describedBy = [
      param.help ? id + '-help' : null,
      sensitive ? id + '-secret' : null,
      error ? id + '-error' : null,
    ].filter(Boolean).join(' ') || undefined

    if (kind === 'bool') {
      return (
        <Field key={param.name} data-param={param.name} data-invalid={error ? true : undefined}>
          <Field orientation="horizontal">
            <Switch
              id={id}
              checked={value === 'true'}
              disabled={disabled}
              onCheckedChange={(checked) => onChange(param.name, checked === true ? 'true' : 'false')}
            />
            <FieldLabel htmlFor={id}>
              {paramLabel(param)}
              {param.required ? <span className="text-danger" aria-hidden="true">*</span> : null}
            </FieldLabel>
          </Field>
          {param.help ? <FieldDescription id={id + '-help'}>{param.help}</FieldDescription> : null}
          {error ? <FieldError id={id + '-error'}>{error}</FieldError> : null}
        </Field>
      )
    }

    if (kind === 'choice' && choiceOptions(param).length) {
      const options = choiceOptions(param)
      return (
        <Field key={param.name} data-param={param.name} data-invalid={error ? true : undefined}>
          <FieldLabel htmlFor={id}>
            {paramLabel(param)}
            {param.required ? <span className="text-danger" aria-hidden="true">*</span> : null}
          </FieldLabel>
          <NativeSelect
            id={id}
            className="w-full max-[959px]:h-10"
            value={value}
            disabled={disabled}
            aria-invalid={error ? true : undefined}
            aria-describedby={describedBy}
            onChange={(event) => onChange(param.name, event.target.value)}
          >
            <option value="">请选择</option>
            {options.map((option) => (
              <option key={option} value={option}>{option}</option>
            ))}
          </NativeSelect>
          {param.help ? <FieldDescription id={id + '-help'}>{param.help}</FieldDescription> : null}
          {error ? <FieldError id={id + '-error'}>{error}</FieldError> : null}
        </Field>
      )
    }

    return (
      <Field key={param.name} data-param={param.name} data-invalid={error ? true : undefined}>
        <FieldLabel htmlFor={id}>
          {paramLabel(param)}
          {param.required ? <span className="text-danger" aria-hidden="true">*</span> : null}
          {sensitive ? <Badge variant="outline">敏感</Badge> : null}
        </FieldLabel>
        {sensitive ? (
          <SecretField
            id={id}
            value={value}
            onChange={(next) => onChange(param.name, next)}
            disabled={disabled}
            invalid={Boolean(error)}
            placeholder={param.placeholder || undefined}
            describedBy={describedBy}
          />
        ) : (
          <Input
            id={id}
            className={cn((kind === 'path' || kind === 'domain' || kind === 'unit') && 'mono')}
            type={kind === 'int' ? 'number' : 'text'}
            inputMode={kind === 'int' ? 'numeric' : undefined}
            autoComplete="off"
            spellCheck={false}
            value={value}
            disabled={disabled}
            aria-invalid={error ? true : undefined}
            aria-describedby={describedBy}
            placeholder={param.placeholder || undefined}
            onChange={(event) => onChange(param.name, event.target.value)}
            onBlur={
              kind === 'domain'
                ? () => {
                    const next = normalizeDomain(values[param.name] ?? '')
                    if (next !== value) onChange(param.name, next)
                  }
                : undefined
            }
          />
        )}
        {param.help ? <FieldDescription id={id + '-help'}>{param.help}</FieldDescription> : null}
        {sensitive ? (
          <FieldDescription id={id + '-secret'}>
            只由本人在此填写；不会出现在预演、报告、执行记录与审计里，执行结束即从表单清空。
          </FieldDescription>
        ) : null}
        {error ? <FieldError id={id + '-error'}>{error}</FieldError> : null}
      </Field>
    )
  }

  return <>{params.map(renderParam)}</>
}