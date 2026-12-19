/* 文件类型图标：Winc（Apache-2.0）的小号文件图标。
 *
 * 图标来自 https://github.com/DEEIX-AI/Winc 的
 * crates/winc-app/assets/file-icons/*-small.svg，原样复制，未改画稿。
 * 完整来源与许可说明见 src/assets/winc-file-icons/NOTICE。
 *
 * 只重用了 SVG 资产；Winc 的 Rust 渲染引擎与客户端代码没有进入本项目。
 * 扩展名 / 文件名的映射在本仓库的 lib/files.ts 中维护。 */

import cIcon from '@/assets/winc-file-icons/c-small.svg'
import codeIcon from '@/assets/winc-file-icons/code-small.svg'
import configIcon from '@/assets/winc-file-icons/config-small.svg'
import fileIcon from '@/assets/winc-file-icons/file-small.svg'
import goIcon from '@/assets/winc-file-icons/go-small.svg'
import javascriptIcon from '@/assets/winc-file-icons/javascript-small.svg'
import jsonIcon from '@/assets/winc-file-icons/json-small.svg'
import markdownIcon from '@/assets/winc-file-icons/markdown-small.svg'
import markupIcon from '@/assets/winc-file-icons/markup-small.svg'
import projectIcon from '@/assets/winc-file-icons/project-small.svg'
import pythonIcon from '@/assets/winc-file-icons/python-small.svg'
import rustIcon from '@/assets/winc-file-icons/rust-small.svg'
import scriptIcon from '@/assets/winc-file-icons/script-small.svg'
import styleIcon from '@/assets/winc-file-icons/style-small.svg'
import tableIcon from '@/assets/winc-file-icons/table-small.svg'
import textIcon from '@/assets/winc-file-icons/text-small.svg'
import typescriptIcon from '@/assets/winc-file-icons/typescript-small.svg'
import { cn } from '@/lib/utils'
import { fileIconKind, type FileIconKind } from '@/lib/files'

const ICONS: Record<FileIconKind, string> = {
  c: cIcon,
  code: codeIcon,
  config: configIcon,
  file: fileIcon,
  go: goIcon,
  javascript: javascriptIcon,
  json: jsonIcon,
  markdown: markdownIcon,
  markup: markupIcon,
  project: projectIcon,
  python: pythonIcon,
  rust: rustIcon,
  script: scriptIcon,
  style: styleIcon,
  table: tableIcon,
  text: textIcon,
  typescript: typescriptIcon,
}

export interface FileTypeIconProps {
  name: string
  className?: string
}

/** 按文件名渲染 16px 图标；装饰性图片，alt 为空。 */
export function FileTypeIcon({ name, className }: FileTypeIconProps) {
  return (
    <img
      src={ICONS[fileIconKind(name)]}
      alt=""
      aria-hidden="true"
      draggable={false}
      className={cn('size-4 shrink-0', className)}
    />
  )
}
