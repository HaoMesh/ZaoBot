/* F-12：容器行接入网站时，site_create 必须带上 B-04 的 origin=docker 与 container。
 * 页面入口仍由 F-11 的网站对话框提供；这里只钉住提交参数。 */

import { describe, expect, it } from 'vitest'
import { editorForCreate, prepareSubmission } from './sites'

describe('F-12 容器接入的 site_create 参数', () => {
  it('从容器预填：origin=docker，container=容器名，备注默认容器名', () => {
    const editor = editorForCreate('proxy', { container: 'web-1', port: 8080, domain: 'app.test' })
    const submission = prepareSubmission(editor, '/tmp/zaobot-smoke/nginx')
    expect(submission.errors).toEqual({})
    expect(submission.params).toMatchObject({
      kind: 'proxy',
      domain: 'app.test',
      remark: 'web-1',
      origin: 'docker',
      container: 'web-1',
      proxy_upstream: '127.0.0.1:8080',
      site_root: '/tmp/zaobot-smoke/nginx',
    })
  })

  it('普通新建不写 origin/container（后端默认 zaobot）', () => {
    const editor = editorForCreate('proxy')
    editor.domain = 'hand.test'
    editor.upstream = '127.0.0.1:3000'
    const submission = prepareSubmission(editor, '/tmp/zaobot-smoke/nginx')
    expect(submission.params).not.toBeNull()
    expect(submission.params).not.toHaveProperty('origin')
    expect(submission.params).not.toHaveProperty('container')
  })
})