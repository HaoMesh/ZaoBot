/* 同源 API 层：cookie 会话、{error,hint} 解析、401 → 会话过期。
 * 与 v1 `js/lib/api.js` 的行为对齐；`auth:false` 的调用（登录、健康检查）
 * 即使 401 也不触发登出。
 *
 * 请求层韧性（F-15b）：
 * - 只有 GET/HEAD 自动重试；网络错误/超时 2 次（200/800ms + 抖动），5xx 1 次；
 * - POST/PUT/DELETE 与调用方 abort 永不重试；
 * - 任何原生 TypeError 都归一成 kind:'network' 的 ApiError，界面拿不到
 *   `Failed to fetch`；最终 network 错误的 display 带「已重试 N 次」。 */

export type ApiErrorKind = 'http' | 'network' | 'timeout' | 'aborted' | 'parse'

export class ApiError extends Error {
  kind: ApiErrorKind
  status?: number
  hint?: string
  /** 后端错误体里的机器码（reauth_required / reauth_failed / …）。 */
  code?: string
  /** 最终错误前实际做过的重试次数（只在网络/超时错误上标注）。 */
  retries?: number
  /** 重试进行中的占位错误，display 用「正在重试…」。 */
  retrying?: boolean
  at?: number
  /** 非 2xx 响应体解析后的原样 JSON（备份/恢复失败时后端把 run 放在 400 里）。 */
  body?: unknown

  constructor(init: {
    kind: ApiErrorKind
    message: string
    status?: number
    hint?: string
    code?: string
    retries?: number
    retrying?: boolean
    body?: unknown
  }) {
    super(init.message)
    this.name = 'ApiError'
    this.kind = init.kind
    this.status = init.status
    this.hint = init.hint
    this.code = init.code
    this.retries = init.retries
    this.retrying = init.retrying
    this.body = init.body
  }

  /** 给界面用的一行文字：错误 + 可选的怎么办。 */
  get display(): string {
    if (this.kind === 'network') {
      if (this.retrying) return '网络连接中断，正在重试…'
      const base = this.retries ? `网络连接中断（已重试 ${this.retries} 次）` : '网络连接中断'
      return this.hint ? `${base}；${this.hint}` : base
    }
    return this.hint ? `${this.message}（${this.hint}）` : this.message
  }
}

export type Api = ReturnType<typeof createApi>

export interface RequestOptions {
  method?: string
  body?: unknown
  query?: Record<string, string | number | boolean | undefined | null>
  signal?: AbortSignal
  timeoutMs?: number
  auth?: boolean
  headers?: Record<string, string>
}

/** XHR 上传选项（ADR-016 决策五）：fetch 不能报告上传进度。
 * `timeoutMs` 缺省 0——上传上限 512 MB，普通请求的 30 秒超时会误杀大文件。 */
export interface UploadOptions extends Omit<RequestOptions, 'method' | 'body'> {
  /** 已发送字节 / 总字节；浏览器拿不到总大小时 total 回退为 Blob.size。 */
  onProgress?: (loaded: number, total: number) => void
}

export interface CreateApiOptions {
  base?: string
  fetchImpl?: typeof fetch
  getUnauthorized?: () => void
  /** 注入后测试不需要真实定时器。 */
  sleep?: (ms: number) => Promise<void>
  /** 注入时间源，测试可固定错误时间戳。 */
  now?: () => number
  /** 注入随机源，测试可让抖动可预测。 */
  random?: () => number
}

const DEFAULT_TIMEOUT = 30000
const NETWORK_RETRY_DELAYS = [200, 800]
const SERVER_RETRY_DELAY = 200
const JITTER_MS = 100
const MAX_NETWORK_RETRIES = 2
const MAX_SERVER_RETRIES = 1

function joinQuery(path: string, query?: RequestOptions['query']): string {
  if (!query) return path
  const parts: string[] = []
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null) continue
    parts.push(`${encodeURIComponent(key)}=${encodeURIComponent(String(value))}`)
  }
  if (!parts.length) return path
  return `${path}${path.includes('?') ? '&' : '?'}${parts.join('&')}`
}

function stripTags(text: string): string {
  return text.replace(/<[^>]*>/g, ' ').replace(/\s+/g, ' ').trim()
}

export function abortedError(): ApiError {
  return new ApiError({ kind: 'aborted', message: '请求已取消' })
}

/** 读取后端错误体的机器码；非 ApiError 或没有 code 时返回 undefined。 */
export function apiErrorCode(error: unknown): string | undefined {
  return error instanceof ApiError && typeof error.code === 'string' ? error.code : undefined
}

export function isApiErrorCode(error: unknown, code: string): boolean {
  return apiErrorCode(error) === code
}

export function timeoutError(timeoutMs: number): ApiError {
  return new ApiError({ kind: 'timeout', message: `请求超时（${timeoutMs / 1000} 秒没有响应）`, hint: '检查网络或代理' })
}

/** 网络失败的唯一出口：非 ApiError 一律变成 kind:'network'。 */
export function networkError(init: { retries?: number; retrying?: boolean; cause?: unknown } = {}): ApiError {
  const error = new ApiError({
    kind: 'network',
    message: '网络连接中断',
    hint: '检查网络或代理，或确认面板进程还在运行',
    retries: init.retries,
    retrying: init.retrying,
  })
  if (init.cause !== undefined) (error as { cause?: unknown }).cause = init.cause
  return error
}

/**
 * 请求层的统一兜底。已经是 ApiError 的原样返回；调用方 abort 优先；
 * 其余（含 fetch 拒绝、读 body 断开、任何原生 TypeError）都是 network。
 */
export function fromError(
  error: unknown,
  context: { timedOut?: boolean; timeoutMs?: number; signal?: AbortSignal } = {},
): ApiError {
  if (error instanceof ApiError) return error
  if (context.signal?.aborted) return abortedError()
  if (context.timedOut) return timeoutError(context.timeoutMs ?? DEFAULT_TIMEOUT)
  return networkError({ cause: error })
}

function parseErrorResponse(status: number, text: string): ApiError {
  try {
    const body: unknown = JSON.parse(text)
    if (body && typeof body === 'object' && typeof (body as { error?: unknown }).error === 'string') {
      const parsed = body as { error: string; hint?: unknown; code?: unknown }
      return new ApiError({
        kind: 'http',
        status,
        message: parsed.error,
        hint: typeof parsed.hint === 'string' ? parsed.hint : undefined,
        code: typeof parsed.code === 'string' ? parsed.code : undefined,
        body: parsed,
      })
    }
    if (body && typeof body === 'object') {
      /* 备份/恢复失败是 400 + { run }：正文保留给页面打开执行报告。 */
      const error = new ApiError({
        kind: 'http',
        status,
        message: `请求失败（${status}）`,
        body,
      })
      return error
    }
  } catch {
    /* 非 JSON 响应走下面的兜底 */
  }
  const snippet = stripTags(text.slice(0, 200)).slice(0, 200)
  return new ApiError({
    kind: 'parse',
    status,
    message: `请求失败（${status}）`,
    hint: snippet || undefined,
  })
}

function isRetryableMethod(method: string): boolean {
  return method === 'GET' || method === 'HEAD'
}

function isServerFailure(error: ApiError): boolean {
  return (error.kind === 'http' || error.kind === 'parse')
    && typeof error.status === 'number'
    && error.status >= 500
}

export function createApi({
  base = '/api',
  fetchImpl = fetch,
  getUnauthorized,
  sleep,
  now = () => Date.now(),
  random = Math.random,
}: CreateApiOptions = {}) {
  const sleepImpl = sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)))

  async function request<T = unknown>(path: string, options: RequestOptions = {}): Promise<T> {
    const { method = 'GET', body, query, signal, timeoutMs = DEFAULT_TIMEOUT, auth = true, headers = {} } = options
    const verb = method.toUpperCase()

    if (signal?.aborted) throw abortedError()

    const init: RequestInit = {
      method: verb,
      credentials: 'same-origin',
      headers: { ...headers },
    }
    if (body !== undefined) {
      init.body = JSON.stringify(body)
      ;(init.headers as Record<string, string>)['content-type'] = 'application/json'
    }

    /* 单次尝试：fetch + 读 body + 解析；任何原生错误在这里归一。 */
    async function attempt(): Promise<T> {
      const controller = new AbortController()
      let timedOut = false
      let timer: ReturnType<typeof setTimeout> | null = null
      const onAbort = () => controller.abort()
      if (signal) signal.addEventListener('abort', onAbort, { once: true })
      if (timeoutMs > 0) {
        timer = setTimeout(() => {
          timedOut = true
          controller.abort()
        }, timeoutMs)
      }

      const fetchInit: RequestInit = { ...init, signal: controller.signal }
      try {
        let response: Response
        try {
          response = await fetchImpl(base + joinQuery(path, query), fetchInit)
        } catch (error) {
          throw fromError(error, { timedOut, timeoutMs, signal })
        }

        if (response.status === 401 && auth !== false) {
          try {
            getUnauthorized?.()
          } catch {
            /* 踢回登录页失败不能盖住原始错误 */
          }
        }

        if (!response.ok) {
          let text: string
          try {
            text = await response.text()
          } catch (error) {
            throw fromError(error, { timedOut, timeoutMs, signal })
          }
          throw parseErrorResponse(response.status, text)
        }

        let text: string
        try {
          text = await response.text()
        } catch (error) {
          throw fromError(error, { timedOut, timeoutMs, signal })
        }
        if (!text.trim()) return null as T
        try {
          return JSON.parse(text) as T
        } catch {
          throw new ApiError({
            kind: 'parse',
            status: response.status,
            message: '响应不是 JSON',
            hint: stripTags(text.slice(0, 200)) || undefined,
          })
        }
      } finally {
        if (timer !== null) clearTimeout(timer)
        signal?.removeEventListener('abort', onAbort)
      }
    }

    const idempotent = isRetryableMethod(verb)
    let networkRetries = 0
    let serverRetries = 0

    for (;;) {
      if (signal?.aborted) throw abortedError()
      try {
        return await attempt()
      } catch (rawError) {
        const error = fromError(rawError, { signal })
        if (idempotent && !signal?.aborted) {
          const retryNetwork = (error.kind === 'network' || error.kind === 'timeout')
            && networkRetries < MAX_NETWORK_RETRIES
          if (retryNetwork) {
            const delay = NETWORK_RETRY_DELAYS[networkRetries] + Math.floor(random() * JITTER_MS)
            networkRetries += 1
            await sleepImpl(delay)
            continue
          }
          const retryServer = isServerFailure(error) && serverRetries < MAX_SERVER_RETRIES
          if (retryServer) {
            serverRetries += 1
            await sleepImpl(SERVER_RETRY_DELAY + Math.floor(random() * JITTER_MS))
            continue
          }
        }
        if (error.kind === 'network' || error.kind === 'timeout') {
          error.retries = networkRetries + serverRetries
          error.at = now()
        }
        throw error
      }
    }
  }

  /**
   * 流式请求（Bot SSE）：不读 body、不加超时、不重试，把 Response 交给调用方
   * 用 getReader() 增量读。非 2xx 与其它请求一样读 body 并抛 ApiError；401 同样
   * 触发会话过期。POST 请求不能因为重试被服务端执行两次。
   */
  async function stream(path: string, options: RequestOptions = {}): Promise<Response> {
    const { method = 'POST', body, query, signal, headers = {}, auth = true } = options
    if (signal?.aborted) throw abortedError()

    const init: RequestInit = {
      method: method.toUpperCase(),
      credentials: 'same-origin',
      headers: { accept: 'text/event-stream', ...headers },
      signal,
    }
    if (body !== undefined) {
      init.body = JSON.stringify(body)
      ;(init.headers as Record<string, string>)['content-type'] = 'application/json'
    }

    let response: Response
    try {
      response = await fetchImpl(base + joinQuery(path, query), init)
    } catch (error) {
      throw fromError(error, { signal })
    }
    if (response.status === 401 && auth !== false) {
      try {
        getUnauthorized?.()
      } catch {
        /* 踢回登录页失败不能盖住原始错误 */
      }
    }
    if (!response.ok) {
      let text: string
      try {
        text = await response.text()
      } catch (error) {
        throw fromError(error, { signal })
      }
      throw parseErrorResponse(response.status, text)
    }
    return response
  }

  /**
   * 原样响应：不解析 JSON、不重试；非 2xx 仍抛同一形状的 ApiError。
   * 401 与普通请求一样触发会话过期（下载接口要求登录）。
   *
   * F-16：`body` 原样交给 fetch（上传的 File/Blob），绝不 JSON.stringify；
   * `method` / `headers` 缺省仍是 GET。日志下载的旧调用只传 query，行为不变。
   */
  async function raw(path: string, options: RequestOptions = {}): Promise<Response> {
    const { method = 'GET', query, signal, auth = true, headers = {}, body } = options
    const init: RequestInit = {
      method: method.toUpperCase(),
      credentials: 'same-origin',
      headers: { ...headers },
      signal,
    }
    if (body !== undefined) init.body = body as BodyInit
    let response: Response
    try {
      response = await fetchImpl(base + joinQuery(path, query), init)
    } catch (error) {
      throw fromError(error, { signal })
    }
    if (response.status === 401 && auth !== false) {
      try {
        getUnauthorized?.()
      } catch {
        /* 踢回登录页失败不能盖住原始错误 */
      }
    }
    if (!response.ok) {
      let text: string
      try {
        text = await response.text()
      } catch (error) {
        throw fromError(error, { signal })
      }
      throw parseErrorResponse(response.status, text)
    }
    return response
  }

  /**
   * XHR 上传（ADR-016 决策五）：fetch 无法报告上传进度。
   * - PUT 原样发送 Blob/File，同源 cookie 用 withCredentials 带上；
   * - 支持 query/headers/signal/onProgress；不做自动重试（调用方决定）；
   * - 2xx 解析 JSON（空正文为 null），非 2xx 与 `raw` 一样复用
   *   `parseErrorResponse`；401 触发 `getUnauthorized`；abort 归一成
   *   kind:'aborted'，网络错误/超时归一成 ApiError。
   */
  function upload<T = unknown>(path: string, body: Blob, options: UploadOptions = {}): Promise<T> {
    const { query, signal, headers = {}, auth = true, timeoutMs = 0, onProgress } = options
    return new Promise<T>((resolve, reject) => {
      if (signal?.aborted) {
        reject(abortedError())
        return
      }

      const xhr = new XMLHttpRequest()
      let settled = false
      let timer: ReturnType<typeof setTimeout> | null = null

      const cleanup = () => {
        if (timer !== null) {
          clearTimeout(timer)
          timer = null
        }
        signal?.removeEventListener('abort', onAbort)
        xhr.upload.onprogress = null
        xhr.onload = null
        xhr.onerror = null
        xhr.onabort = null
      }

      const finish = (action: () => void) => {
        if (settled) return
        settled = true
        cleanup()
        action()
      }

      const fail = (error: ApiError) => finish(() => reject(error))
      const onAbort = () => {
        /* 先结算并清掉 xhr 回调再 abort：某些实现会同步触发 onabort，
         * 不能让它覆盖调用方自己的取消语义。 */
        fail(abortedError())
        xhr.abort()
      }

      xhr.open('PUT', base + joinQuery(path, query), true)
      xhr.withCredentials = true
      for (const [name, value] of Object.entries(headers)) xhr.setRequestHeader(name, value)

      xhr.upload.onprogress = (event) => {
        if (!onProgress) return
        const total = event.lengthComputable ? event.total : body.size
        onProgress(event.loaded, total)
      }

      xhr.onload = () => {
        const text = xhr.responseText ?? ''
        if (xhr.status === 401 && auth !== false) {
          try {
            getUnauthorized?.()
          } catch {
            /* 踢回登录页失败不能盖住原始错误 */
          }
        }
        if (xhr.status >= 200 && xhr.status < 300) {
          if (!text.trim()) {
            finish(() => resolve(null as T))
            return
          }
          try {
            const parsed = JSON.parse(text) as T
            finish(() => resolve(parsed))
          } catch {
            fail(new ApiError({
              kind: 'parse',
              status: xhr.status,
              message: '响应不是 JSON',
              hint: stripTags(text.slice(0, 200)) || undefined,
            }))
          }
          return
        }
        fail(parseErrorResponse(xhr.status, text))
      }
      xhr.onerror = () => fail(networkError())
      xhr.onabort = () => fail(abortedError())

      if (signal) signal.addEventListener('abort', onAbort, { once: true })
      if (timeoutMs > 0) {
        timer = setTimeout(() => {
          fail(timeoutError(timeoutMs))
          xhr.abort()
        }, timeoutMs)
      }

      try {
        xhr.send(body)
      } catch (error) {
        fail(fromError(error))
      }
    })
  }

  return {
    get: <T = unknown>(path: string, options: RequestOptions = {}) => request<T>(path, { ...options, method: 'GET' }),
    head: <T = unknown>(path: string, options: RequestOptions = {}) => request<T>(path, { ...options, method: 'HEAD' }),
    post: <T = unknown>(path: string, body?: unknown, options: RequestOptions = {}) => request<T>(path, { ...options, method: 'POST', body }),
    put: <T = unknown>(path: string, body?: unknown, options: RequestOptions = {}) => request<T>(path, { ...options, method: 'PUT', body }),
    del: <T = unknown>(path: string, body?: unknown, options: RequestOptions = {}) => request<T>(path, { ...options, method: 'DELETE', body }),
    raw,
    upload,
    stream,
  }
}