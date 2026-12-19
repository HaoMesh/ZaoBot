/* CodeMirror 6 语言扩展：按文件语言动态加载，未知语言回退纯文本。
 *
 * 所有 import 都是动态的，Vite 会把每种语言拆成独立 chunk；编辑器主 chunk 只
 * 包含 CM6 内核。新增语言时在这里加映射即可，页面不感知具体语言包。 */

import type { Extension } from '@codemirror/state'
import { StreamLanguage } from '@codemirror/language'
import type { PreviewLanguage } from '@/lib/files'

const cache = new Map<PreviewLanguage, Promise<Extension | null>>()

async function load(language: PreviewLanguage): Promise<Extension | null> {
  switch (language) {
    case 'typescript':
    case 'tsx':
    case 'javascript':
    case 'jsx': {
      const { javascript } = await import('@codemirror/lang-javascript')
      return javascript({
        typescript: language === 'typescript' || language === 'tsx',
        jsx: language === 'tsx' || language === 'jsx',
      })
    }
    case 'json': {
      const { json } = await import('@codemirror/lang-json')
      return json()
    }
    case 'yaml': {
      const { yaml } = await import('@codemirror/lang-yaml')
      return yaml()
    }
    case 'bash':
    case 'makefile': {
      const { shell } = await import('@codemirror/legacy-modes/mode/shell')
      return StreamLanguage.define(shell)
    }
    case 'nginx': {
      const { nginx } = await import('@codemirror/legacy-modes/mode/nginx')
      return StreamLanguage.define(nginx)
    }
    case 'rust': {
      const { rust } = await import('@codemirror/lang-rust')
      return rust()
    }
    case 'markdown': {
      const { markdown } = await import('@codemirror/lang-markdown')
      return markdown()
    }
    case 'html': {
      const { html } = await import('@codemirror/lang-html')
      return html()
    }
    case 'xml': {
      const { xml } = await import('@codemirror/lang-xml')
      return xml()
    }
    case 'css': {
      const { css } = await import('@codemirror/lang-css')
      return css()
    }
    case 'scss': {
      const { sass } = await import('@codemirror/lang-sass')
      return sass()
    }
    case 'php': {
      const { php } = await import('@codemirror/lang-php')
      return php()
    }
    case 'python': {
      const { python } = await import('@codemirror/lang-python')
      return python()
    }
    case 'go': {
      const { go } = await import('@codemirror/lang-go')
      return go()
    }
    case 'sql': {
      const { sql } = await import('@codemirror/lang-sql')
      return sql()
    }
    case 'toml': {
      const { toml } = await import('@codemirror/legacy-modes/mode/toml')
      return StreamLanguage.define(toml)
    }
    case 'ini': {
      const { properties } = await import('@codemirror/legacy-modes/mode/properties')
      return StreamLanguage.define(properties)
    }
    case 'dockerfile': {
      const { dockerFile } = await import('@codemirror/legacy-modes/mode/dockerfile')
      return StreamLanguage.define(dockerFile)
    }
    case 'plaintext':
      return null
    default:
      return null
  }
}

/** 同一语言只加载一次；加载失败按纯文本处理，不阻塞编辑。 */
export function loadLanguage(language: PreviewLanguage): Promise<Extension | null> {
  let pending = cache.get(language)
  if (!pending) {
    pending = load(language).catch(() => null)
    cache.set(language, pending)
  }
  return pending
}
