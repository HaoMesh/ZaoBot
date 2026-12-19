import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, createApi, fromError } from './api'

function fakeResponse(status: number, body: string): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    text: async () => body,
  } as Response
}

function immediateSleep() {
  const sleeps: number[] = []
  return {
    sleeps,
    sleep: async (ms: number) => {
      sleeps.push(ms)
    },
  }
}

function textFailure(): Response {
  return {
    ok: true,
    status: 200,
    text: async () => {
      throw new TypeError('Failed to fetch')
    },
  } as unknown as Response
}

function networkFailure(): TypeError {
  return new TypeError('Failed to fetch')
}

describe('api 层', () => {
  it('401 且 auth 未关闭时触发登出回调', async () => {
    const onUnauthorized = vi.fn()
    const fetchImpl = vi.fn(async () => fakeResponse(401, ''))
    const api = createApi({ fetchImpl: fetchImpl as unknown as typeof fetch, getUnauthorized: onUnauthorized })

    await expect(api.get('/auth/me')).rejects.toBeInstanceOf(ApiError)
    expect(onUnauthorized).toHaveBeenCalledTimes(1)
    // 401 不是重试对象
    expect(fetchImpl).toHaveBeenCalledTimes(1)
  })

  it('auth:false 的 401 不触发登出（登录/健康检查）', async () => {
    const onUnauthorized = vi.fn()
    const fetchImpl = vi.fn(async () => fakeResponse(401, ''))
    const api = createApi({ fetchImpl: fetchImpl as unknown as typeof fetch, getUnauthorized: onUnauthorized })

    await expect(api.get('/auth/me', { auth: false })).rejects.toMatchObject({ status: 401 })
    expect(onUnauthorized).not.toHaveBeenCalled()
    expect(fetchImpl).toHaveBeenCalledTimes(1)
  })

  it('解析后端的 {error,hint} 与状态码（GET 5xx 重试一次）', async () => {
    const fetchImpl = vi.fn(async () =>
      fakeResponse(500, JSON.stringify({ error: '系统信息读取失败', hint: '稍后再试' })),
    )
    const { sleep } = immediateSleep()
    const api = createApi({ fetchImpl: fetchImpl as unknown as typeof fetch, sleep })

    const error = await api.get('/system/info').catch((reason: unknown) => reason)
    expect(error).toBeInstanceOf(ApiError)
    expect((error as ApiError).message).toBe('系统信息读取失败')
    expect((error as ApiError).hint).toBe('稍后再试')
    expect((error as ApiError).status).toBe(500)
    expect(fetchImpl).toHaveBeenCalledTimes(2)
  })

  it('成功响应解析 JSON，并按 query 拼 URL、同源 cookie', async () => {
    const fetchImpl = vi.fn(async () => fakeResponse(200, JSON.stringify({ items: [] })))
    const api = createApi({ fetchImpl: fetchImpl as unknown as typeof fetch })

    const data = await api.get('/audit', { query: { limit: 30 } })
    expect(data).toEqual({ items: [] })
    expect(fetchImpl).toHaveBeenCalledWith(
      '/api/audit?limit=30',
      expect.objectContaining({ credentials: 'same-origin', method: 'GET' }),
    )
  })
})

describe('请求层韧性（F-15b）', () => {
  it('GET：前两次 fetch 拒绝、第三次成功，退避 200/800ms + 抖动', async () => {
    const fetchImpl = vi
      .fn<typeof fetch>()
      .mockRejectedValueOnce(networkFailure())
      .mockRejectedValueOnce(networkFailure())
      .mockResolvedValueOnce(fakeResponse(200, JSON.stringify({ ok: true })))
    const { sleep, sleeps } = immediateSleep()
    const api = createApi({ fetchImpl, sleep, random: () => 0 })

    await expect(api.get('/overview')).resolves.toEqual({ ok: true })
    expect(fetchImpl).toHaveBeenCalledTimes(3)
    expect(sleeps).toEqual([200, 800])
  })

  it('HEAD 与 GET 同规则：网络错误重试 2 次', async () => {
    const fetchImpl = vi
      .fn<typeof fetch>()
      .mockRejectedValueOnce(networkFailure())
      .mockRejectedValueOnce(networkFailure())
      .mockResolvedValueOnce(fakeResponse(200, ''))
    const { sleep, sleeps } = immediateSleep()
    const api = createApi({ fetchImpl, sleep, random: () => 0 })

    await api.head('/overview')
    expect(fetchImpl).toHaveBeenCalledTimes(3)
    expect(fetchImpl.mock.calls[0][1]).toMatchObject({ method: 'HEAD' })
    expect(sleeps).toEqual([200, 800])
  })

  it('GET 持续网络失败：最终文案中文可读、含已重试 2 次、不含 Failed to fetch', async () => {
    const fetchImpl = vi.fn<typeof fetch>().mockRejectedValue(networkFailure())
    const { sleep } = immediateSleep()
    const api = createApi({ fetchImpl, sleep, random: () => 0, now: () => 4242 })

    const error = await api.get('/overview').catch((reason: unknown) => reason)
    expect(error).toBeInstanceOf(ApiError)
    expect((error as ApiError).kind).toBe('network')
    expect((error as ApiError).retries).toBe(2)
    expect((error as ApiError).at).toBe(4242)
    expect((error as ApiError).display).toContain('网络连接中断（已重试 2 次）')
    expect((error as ApiError).display).not.toContain('Failed to fetch')
    expect((error as ApiError).display).toContain('检查网络或代理')
    expect(fetchImpl).toHaveBeenCalledTimes(3)
  })

  it('POST/PUT/DELETE 网络失败不重试（请求计数 1）', async () => {
    for (const [name, invoke] of [
      ['POST', (api: ReturnType<typeof createApi>) => api.post('/env/scan', {})],
      ['PUT', (api: ReturnType<typeof createApi>) => api.put('/sites/a.com', {})],
      ['DELETE', (api: ReturnType<typeof createApi>) => api.del('/sites/a.com', {})],
    ] as const) {
      const fetchImpl = vi.fn<typeof fetch>().mockRejectedValue(networkFailure())
      const { sleep, sleeps } = immediateSleep()
      const api = createApi({ fetchImpl, sleep })
      const error = await invoke(api).catch((reason: unknown) => reason)
      expect((error as ApiError).kind, name).toBe('network')
      expect((error as ApiError).retries, name).toBe(0)
      expect((error as ApiError).display, name).not.toContain('Failed to fetch')
      expect(fetchImpl, name).toHaveBeenCalledTimes(1)
      expect(sleeps, name).toEqual([])
    }
  })

  it('调用方 abort 不重试、不退避', async () => {
    const controller = new AbortController()
    const fetchImpl = vi.fn<typeof fetch>((_url, init) => new Promise((_resolve, reject) => {
      init?.signal?.addEventListener('abort', () => {
        const error = new Error('aborted')
        error.name = 'AbortError'
        reject(error)
      })
    }))
    const { sleep, sleeps } = immediateSleep()
    const api = createApi({ fetchImpl, sleep })
    const promise = api.get('/slow', { signal: controller.signal, timeoutMs: 0 })
    controller.abort()
    await expect(promise).rejects.toMatchObject({ kind: 'aborted' })
    expect(fetchImpl).toHaveBeenCalledTimes(1)
    expect(sleeps).toEqual([])
  })

  it('GET 5xx 只重试 1 次；POST 5xx 不重试', async () => {
    const getFetch = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(fakeResponse(502, 'bad gateway'))
      .mockResolvedValueOnce(fakeResponse(503, 'still down'))
    const { sleep, sleeps } = immediateSleep()
    const getApi = createApi({ fetchImpl: getFetch, sleep, random: () => 0 })
    await expect(getApi.get('/overview')).rejects.toMatchObject({ status: 503 })
    expect(getFetch).toHaveBeenCalledTimes(2)
    expect(sleeps).toHaveLength(1)

    const postFetch = vi.fn<typeof fetch>().mockResolvedValue(fakeResponse(503, 'busy'))
    const postApi = createApi({ fetchImpl: postFetch, sleep })
    await expect(postApi.post('/playbooks/run', {})).rejects.toMatchObject({ status: 503 })
    expect(postFetch).toHaveBeenCalledTimes(1)
  })

  it('读 body 时原生 TypeError 会被归一并重试，最终成功', async () => {
    const fetchImpl = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce(textFailure())
      .mockResolvedValueOnce(textFailure())
      .mockResolvedValueOnce(fakeResponse(200, JSON.stringify({ ok: true })))
    const { sleep, sleeps } = immediateSleep()
    const api = createApi({ fetchImpl, sleep, random: () => 0 })

    await expect(api.get('/overview')).resolves.toEqual({ ok: true })
    expect(fetchImpl).toHaveBeenCalledTimes(3)
    expect(sleeps).toEqual([200, 800])
  })

  it('fromError 把任何非 ApiError 变成 network，原生文本不透出', () => {
    for (const raw of [new TypeError('Failed to fetch'), new Error('socket closed'), 'boom', null]) {
      const error = fromError(raw)
      expect(error).toBeInstanceOf(ApiError)
      expect(error.kind).toBe('network')
      expect(error.display).not.toContain('Failed to fetch')
    }
    const original = new ApiError({ kind: 'http', status: 500, message: '服务端错误' })
    expect(fromError(original)).toBe(original)
    expect(new ApiError({ kind: 'network', message: '网络连接中断', retrying: true }).display)
      .toBe('网络连接中断，正在重试…')
  })
})
describe('raw：上传用的原样请求（F-16）', () => {
  it('PUT 把 File 原样交给 fetch，不改 JSON、不改 content-type', async () => {
    const body = new File(['abc'], 'up.txt', { type: 'text/plain' })
    const response = fakeResponse(200, JSON.stringify({ bytes: 3 }))
    const fetchImpl = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => response)
    const api = createApi({ fetchImpl: fetchImpl as unknown as typeof fetch })

    const result = await api.raw('/files/upload', {
      method: 'PUT',
      query: { path: '/tmp/up.txt', overwrite: '0' },
      headers: { 'content-type': 'application/octet-stream' },
      body,
    })
    expect(result).toBe(response)
    const [url, init] = fetchImpl.mock.calls[0]
    if (!init) throw new Error('raw 没有把 init 交给 fetch')
    expect(url).toBe('/api/files/upload?path=%2Ftmp%2Fup.txt&overwrite=0')
    expect(init.method).toBe('PUT')
    expect(init.body).toBe(body)
    expect(init.headers).toEqual({ 'content-type': 'application/octet-stream' })
    expect(init.credentials).toBe('same-origin')
  })

  it('非 2xx 仍抛 {error,hint} 的 ApiError', async () => {
    const fetchImpl = vi.fn(async () =>
      fakeResponse(409, JSON.stringify({ error: '目标已存在或已被改过：/tmp/up.txt', hint: '同名文件需要显式覆盖' })),
    )
    const api = createApi({ fetchImpl: fetchImpl as unknown as typeof fetch })
    await expect(api.raw('/files/upload', { method: 'PUT', body: new File(['x'], 'up.txt') }))
      .rejects.toMatchObject({ status: 409, message: '目标已存在或已被改过：/tmp/up.txt', hint: '同名文件需要显式覆盖' })
  })
})

describe('upload：XHR 上传（ADR-016 决策五）', () => {
  class FakeXhr {
    static instances: FakeXhr[] = []
    method = ''
    url = ''
    async = true
    withCredentials = false
    requestHeaders: Record<string, string> = {}
    status = 200
    responseText = ''
    sentBody: unknown = null
    aborted = false
    upload: { onprogress: ((event: ProgressEvent) => void) | null } = { onprogress: null }
    onload: (() => void) | null = null
    onerror: (() => void) | null = null
    onabort: (() => void) | null = null
    ontimeout: (() => void) | null = null

    constructor() {
      FakeXhr.instances.push(this)
    }

    open(method: string, url: string, async = true) {
      this.method = method
      this.url = url
      this.async = async
    }

    setRequestHeader(name: string, value: string) {
      this.requestHeaders[name] = value
    }

    send(body: unknown) {
      this.sentBody = body
    }

    abort() {
      this.aborted = true
      this.onabort?.()
    }

    progress(loaded: number, total: number, lengthComputable = true) {
      this.upload.onprogress?.({ loaded, total, lengthComputable } as ProgressEvent)
    }

    respond(status: number, body: string) {
      this.status = status
      this.responseText = body
      this.onload?.()
    }

    fail() {
      this.onerror?.()
    }
  }

  function xhrApi(options: Parameters<typeof createApi>[0] = {}) {
    FakeXhr.instances = []
    vi.stubGlobal('XMLHttpRequest', FakeXhr)
    const api = createApi(options)
    return { api, last: () => FakeXhr.instances[FakeXhr.instances.length - 1] }
  }

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  it('PUT + query/headers/withCredentials；进度回调与 2xx JSON', async () => {
    const { api, last } = xhrApi()
    const file = new File(['hello'], 'a.txt', { type: 'text/plain' })
    const progress = vi.fn()

    const promise = api.upload<{ bytes: number }>('/files/upload', file, {
      query: { path: '/tmp/a b.txt', overwrite: '0' },
      headers: { 'content-type': 'application/octet-stream' },
      onProgress: progress,
    })
    const xhr = last()
    expect(xhr.method).toBe('PUT')
    expect(xhr.url).toBe('/api/files/upload?path=%2Ftmp%2Fa%20b.txt&overwrite=0')
    expect(xhr.async).toBe(true)
    expect(xhr.withCredentials).toBe(true)
    expect(xhr.requestHeaders).toEqual({ 'content-type': 'application/octet-stream' })
    expect(xhr.sentBody).toBe(file)

    xhr.progress(2, 5)
    expect(progress).toHaveBeenLastCalledWith(2, 5)
    /* 浏览器拿不到总大小时回退为 Blob.size，不显示假百分比。 */
    xhr.progress(3, 0, false)
    expect(progress).toHaveBeenLastCalledWith(3, file.size)

    xhr.respond(200, JSON.stringify({ bytes: 5 }))
    await expect(promise).resolves.toEqual({ bytes: 5 })
  })

  it('非 2xx 复用 {error,hint} 的 ApiError', async () => {
    const { api, last } = xhrApi()
    const promise = api.upload('/files/upload', new File(['x'], 'up.txt'))
    last().respond(409, JSON.stringify({
      error: '目标已存在或已被改过：/tmp/up.txt',
      hint: '同名文件需要显式覆盖',
    }))
    await expect(promise).rejects.toMatchObject({
      status: 409,
      message: '目标已存在或已被改过：/tmp/up.txt',
      hint: '同名文件需要显式覆盖',
    })
  })

  it('401 触发登出回调并抛出状态 401', async () => {
    const onUnauthorized = vi.fn()
    const { api, last } = xhrApi({ getUnauthorized: onUnauthorized })
    const promise = api.upload('/files/upload', new File(['x'], 'up.txt'))
    last().respond(401, '')
    await expect(promise).rejects.toMatchObject({ status: 401 })
    expect(onUnauthorized).toHaveBeenCalledTimes(1)
  })

  it('调用方 abort 归一成 aborted，且确实 abort 了 XHR', async () => {
    const controller = new AbortController()
    const { api, last } = xhrApi()
    const promise = api.upload('/files/upload', new File(['x'], 'up.txt'), {
      signal: controller.signal,
    })
    const xhr = last()
    controller.abort()
    await expect(promise).rejects.toMatchObject({ kind: 'aborted' })
    expect(xhr.aborted).toBe(true)
  })

  it('网络错误归一成中文 network ApiError', async () => {
    const { api, last } = xhrApi()
    const promise = api.upload('/files/upload', new File(['x'], 'up.txt'))
    last().fail()
    const error = await promise.catch((reason: unknown) => reason)
    expect(error).toBeInstanceOf(ApiError)
    expect(error).toMatchObject({ kind: 'network' })
    expect((error as ApiError).display).not.toContain('Failed to fetch')
  })

  it('2xx 空正文返回 null（204）', async () => {
    const { api, last } = xhrApi()
    const promise = api.upload('/files/upload', new File([], 'empty.txt'))
    last().respond(204, '')
    await expect(promise).resolves.toBeNull()
  })
})

describe('ApiError 形状（D1，旧 errors.test 折算）', () => {
  it('ApiError 默认字段与 display：有 hint 用中文括号，无 hint 就是 message', () => {
    const defaults = new ApiError({ kind: 'http', message: '请求失败' })
    expect(defaults.name).toBe('ApiError')
    expect(defaults.kind).toBe('http')
    expect(defaults.status).toBeUndefined()
    expect(defaults.hint).toBeUndefined()
    expect(defaults.display).toBe('请求失败')

    const withHint = new ApiError({ kind: 'http', status: 500, message: '保存失败', hint: '稍后再试' })
    expect(withHint.status).toBe(500)
    expect(withHint.hint).toBe('稍后再试')
    expect(withHint.display).toBe('保存失败（稍后再试）')

    const network = new ApiError({ kind: 'network', message: '网络连接中断', retries: 2 })
    expect(network.display).toContain('已重试 2 次')
    expect(new ApiError({ kind: 'network', message: '网络连接中断', retrying: true }).display).toContain('正在重试')
  })
})

describe('请求选项（D1，旧 api.test 缺口）', () => {
  it('timeoutMs 为 0 表示不限时', async () => {
    const fetchImpl = vi.fn(async () => fakeResponse(200, JSON.stringify({ ok: true })))
    const api = createApi({ fetchImpl: fetchImpl as unknown as typeof fetch })
    await expect(api.get('/slow', { timeoutMs: 0 })).resolves.toEqual({ ok: true })
    expect(fetchImpl).toHaveBeenCalledTimes(1)
  })

  it('raw 返回 Response，供上传/下载读流', async () => {
    const response = fakeResponse(200, 'binary')
    const fetchImpl = vi.fn<typeof fetch>(async () => response)
    const api = createApi({ fetchImpl })
    await expect(api.raw('/files/download', { query: { path: '/a' } })).resolves.toBe(response)
    expect(fetchImpl.mock.calls[0][0]).toBe('/api/files/download?path=%2Fa')
  })

  it('base 可以换', async () => {
    const fetchImpl = vi.fn<typeof fetch>(async () => fakeResponse(200, '{}'))
    const api = createApi({ base: '/api/v2', fetchImpl })
    await api.get('/x')
    expect(fetchImpl.mock.calls[0][0]).toBe('/api/v2/x')
  })
})
