/* 两步验证二维码：qrcode-generator（MIT）生成模块矩阵，React 画成 SVG。
 *
 * 为什么不用 createSvgTag/createDataURL：前者要 innerHTML，后者依赖 data: 图源；
 * 二者在 Strict CSP / 文本注入口径下都不合适。这里只读 isDark()，用 <path>
 * 画方块，纯文本属性，CSP 与暗色主题都安全（二维码固定深底浅色，保证可扫）。 */

import { useMemo } from 'react'
import qrcode from '@/lib/qrcode-generator'

export interface QrMatrix {
  count: number
  isDark: (row: number, col: number) => boolean
}

/** 供测试断言的矩阵；失败（数据过长）返回 null。 */
export function qrMatrix(text: string): QrMatrix | null {
  try {
    const code = qrcode(0, 'M')
    code.addData(text)
    code.make()
    const count = code.getModuleCount()
    return {
      count,
      isDark: (row: number, col: number) => code.isDark(row, col),
    }
  } catch {
    return null
  }
}

export function QrCode({ text, label = '两步验证二维码' }: { text: string; label?: string }) {
  const matrix = useMemo(() => qrMatrix(text), [text])

  if (!matrix) {
    return <p className="text-xs text-warn">二维码生成失败；请使用下方密钥手动添加。</p>
  }

  const count = matrix.count
  let path = ''
  for (let row = 0; row < count; row += 1) {
    for (let col = 0; col < count; col += 1) {
      if (matrix.isDark(row, col)) path += 'M' + col + ' ' + row + 'h1v1h-1z'
    }
  }

  return (
    <div className="inline-flex rounded-md border border-border bg-white p-2">
      <svg
        role="img"
        aria-label={label}
        viewBox={'0 0 ' + count + ' ' + count}
        className="size-40"
        shapeRendering="crispEdges"
      >
        <rect width={count} height={count} fill="#ffffff" />
        <path d={path} fill="#000000" />
      </svg>
    </div>
  )
}