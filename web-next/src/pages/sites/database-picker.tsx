/* F-20：新建 PHP 站点对话框里的「数据库」字段。
 *
 * 只在 PHP + 新建时挂载，所以列表页/编辑对话框不会为它发数据库请求。
 * 选项与数据库页共用 lib/db.ts 的 connectionChoices 模型（只读使用）；
 * 只创建空库，用户与授权仍在数据库页完成。 */

import { useId } from 'react'
import { Field, FieldDescription, FieldError, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { NativeSelect } from '@/components/ui/native-select'
import {
  connectionChoices,
  dbNameError,
  localInstances,
  useDbConnections,
  useDbInstances,
} from '@/lib/db'
import { dbNameFromDomain, parseDatabaseChoice, type EditorState } from '@/lib/sites'

export interface DatabasePickerProps {
  editor: EditorState
  disabled?: boolean
  onUpdate: (patch: Partial<EditorState>) => void
}

export function DatabasePicker({ editor, disabled = false, onUpdate }: DatabasePickerProps) {
  const prefix = useId()
  const selectId = prefix + '-database'
  const nameId = prefix + '-database-name'

  const instances = useDbInstances()
  const connections = useDbConnections()
  const choices = connectionChoices(localInstances(instances.data?.items), connections.data?.items)

  const selected = editor.database || 'none'
  const known = selected !== 'none' && choices.some((choice) => choice.key === selected)
  const choice = selected !== 'none' ? parseDatabaseChoice(selected) : null
  const nameError = choice ? dbNameError(choice.engine, editor.databaseName) : null
  /* 能实时校验时以实时结果为准；只有选择键本身不合法时才回落到提交时的错误。 */
  const error = choice ? nameError : editor.errors.database || null
  const loading = (instances.isPending || connections.isPending) && choices.length === 0
  const failed = instances.isError || connections.isError

  let hint: string
  if (loading) hint = '正在读取数据库实例…'
  else if (failed && choices.length === 0) hint = '数据库实例读取失败；可先建站点，稍后到数据库页建库。'
  else if (choices.length === 0) hint = '未发现数据库实例或连接；可先到数据库页配置。'
  else hint = '只创建一个空库；用户与授权请到数据库页完成。'

  return (
    <>
      <Field>
        <FieldLabel htmlFor={selectId}>数据库</FieldLabel>
        <NativeSelect
          id={selectId}
          className="w-full max-[959px]:h-10"
          value={selected}
          disabled={disabled}
          onChange={(event) => {
            const value = event.target.value
            onUpdate({
              database: value,
              ...(value !== 'none' && !editor.databaseName
                ? { databaseName: dbNameFromDomain(editor.domain) }
                : {}),
            })
          }}
        >
          <option value="none">不创建</option>
          {choices.map((item) => (
            <option key={item.key} value={item.key}>{item.label}</option>
          ))}
          {selected !== 'none' && !known ? (
            <option value={selected} disabled>当前选择的实例不可用</option>
          ) : null}
        </NativeSelect>
        <FieldDescription>{hint}</FieldDescription>
      </Field>

      {selected !== 'none' ? (
        <Field data-invalid={error ? true : undefined}>
          <FieldLabel htmlFor={nameId}>
            数据库名 <span className="text-danger" aria-hidden="true">*</span>
          </FieldLabel>
          <Input
            id={nameId}
            className="mono"
            value={editor.databaseName}
            disabled={disabled}
            autoComplete="off"
            spellCheck={false}
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? nameId + '-error' : undefined}
            onChange={(event) => onUpdate({ databaseName: event.target.value })}
          />
          {error ? (
            <FieldError id={nameId + '-error'}>{error}</FieldError>
          ) : (
            <FieldDescription>
              默认由域名生成；MySQL 允许大写，PostgreSQL 只用小写。
            </FieldDescription>
          )}
        </Field>
      ) : null}
    </>
  )
}
