/* 上传队列（F-16 / ADR-016）：顺序 PUT /files/upload?path=&overwrite=0。
 *
 * - 上传进度走 XHR（`api.upload`）；队列并发仍为 1，但上传中允许继续添加，
 *   当前任务结束后自动开始下一个。
 * - 暂停 = abort 当前 XHR。后端没有分片/断点续传，继续会从 0 重新上传，
 *   界面必须明确这一点；队列不伪造「已续传」。
 * - 同名 409 不自动覆盖：用户可覆盖、重命名后重试或跳过。宿主配置的覆盖
 *   仍由服务端先备份。
 * - 单个文件失败不阻止后面的文件；一批成功结束后只刷新一次目录。
 * - 超过后端 512 MB 上限的文件在入队时直接标错，不发 XHR；空文件照常上传。
 * - 切换目录/卸载时中止在途请求并清空队列，避免路径串目录。 */

import { useCallback, useEffect, useRef, useState } from 'react'
import {
  fileErrorInfo,
  formatSize,
  invalidEntryName,
  uploadFile,
  type FileReauth,
} from '@/lib/files'
import { useServices } from '@/lib/services'
import type { UploadTask } from './dialogs'

/** 后端 `routes_files` 的单文件硬上限。 */
export const MAX_UPLOAD_BYTES = 512 * 1024 * 1024

export interface UploadQueueApi {
  tasks: UploadTask[]
  /** 有任务正在上传（排队/暂停不算）。 */
  active: boolean
  add: (files: File[]) => void
  pause: (id: number) => void
  resume: (id: number) => void
  retry: (id: number) => void
  prioritize: (id: number) => void
  cancel: (id: number) => void
  remove: (id: number) => void
  overwrite: (id: number) => void
  skip: (id: number) => void
  /** 校验非法名时返回中文错误；成功后返回 null 并自动排队重试。 */
  rename: (id: number, newName: string) => string | null
  clearFinished: () => void
}

export function useUploadQueue(
  dir: string,
  onDone: () => void,
  withReauth: FileReauth,
): UploadQueueApi {
  const { api } = useServices()
  const [tasks, setTasksState] = useState<UploadTask[]>([])
  const tasksRef = useRef<UploadTask[]>([])
  const seq = useRef(0)
  /* 调度器/在途请求都用 ref：add 与进度回调不能依赖某次渲染的闭包。 */
  const runningRef = useRef(false)
  const controllersRef = useRef(new Map<number, AbortController>())
  /* 目录切换代次：旧目录迟到的进度/成功/失败不能落到新队列。 */
  const generationRef = useRef(0)
  const refreshNeededRef = useRef(false)
  const dirRef = useRef(dir)
  dirRef.current = dir
  const onDoneRef = useRef(onDone)
  onDoneRef.current = onDone
  const mountedRef = useRef(true)

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  const commit = useCallback((next: UploadTask[]) => {
    tasksRef.current = next
    if (mountedRef.current) setTasksState(next)
  }, [])

  const update = useCallback((id: number, patch: Partial<UploadTask>) => {
    const index = tasksRef.current.findIndex((task) => task.id === id)
    if (index < 0) return
    const next = tasksRef.current.slice()
    next[index] = { ...next[index], ...patch }
    commit(next)
  }, [commit])

  const runTask = useCallback(async (id: number): Promise<void> => {
    const task = tasksRef.current.find((item) => item.id === id)
    if (!task || task.state !== 'queued') return
    /* 所有 queued→上传的入口最终都经过这里；重试也不能绕过 512 MB 预检查。 */
    if (task.file.size > MAX_UPLOAD_BYTES) {
      update(id, { state: 'error', progress: undefined, message: '超过 512 MB 上限' })
      return
    }

    const generation = generationRef.current
    const controller = new AbortController()
    controllersRef.current.set(id, controller)
    const total = task.file.size
    update(id, { state: 'uploading', message: undefined, progress: { loaded: 0, total } })

    /* 每个文件的事件可能非常密：同一百分比且不足 100ms 不 setState。 */
    let lastProgressAt = 0
    let lastPercent = -1
    try {
      const out = await withReauth(
        (options) => uploadFile(api, dirRef.current, task.file, task.overwrite === true, {
          ...options,
          signal: controller.signal,
          name: task.targetName,
          onProgress: (loaded, size) => {
            if (generation !== generationRef.current || controller.signal.aborted) return
            const percent = size > 0 ? Math.round((loaded / size) * 100) : 100
            const now = Date.now()
            if (now - lastProgressAt < 100 && percent === lastPercent) return
            lastProgressAt = now
            lastPercent = percent
            update(id, { progress: { loaded, total: size } })
          },
        }),
        'upload',
      )
      if (generation !== generationRef.current) return
      if (!tasksRef.current.some((item) => item.id === id)) return
      update(id, {
        state: 'done',
        progress: { loaded: total, total },
        message: formatSize(out.bytes),
      })
      refreshNeededRef.current = true
    } catch (error) {
      /* 主动暂停/取消/切目录已各自落状态或移除任务；中止不是失败。 */
      if (generation !== generationRef.current) return
      if (!tasksRef.current.some((item) => item.id === id)) return
      if (controller.signal.aborted) return
      const info = fileErrorInfo(error)
      if (info.status === 409) {
        update(id, {
          state: 'conflict',
          progress: undefined,
          message: info.hint || '目标已存在；点「覆盖」替换。',
        })
      } else {
        update(id, {
          state: 'error',
          message: info.hint ? `${info.message}（${info.hint}）` : info.message,
        })
      }
    } finally {
      if (controllersRef.current.get(id) === controller) controllersRef.current.delete(id)
    }
  }, [api, update, withReauth])

  const pump = useCallback(async (): Promise<void> => {
    if (runningRef.current) return
    runningRef.current = true
    try {
      for (;;) {
        const next = tasksRef.current.find((task) => task.state === 'queued')
        if (!next) break
        await runTask(next.id)
      }
    } finally {
      runningRef.current = false
      /* 成功一批只刷新一次；不在每个进度事件里打列表。 */
      if (refreshNeededRef.current && mountedRef.current) {
        refreshNeededRef.current = false
        onDoneRef.current()
      }
      /* add/恢复恰好发生在退出前一刻时，finally 之前的那次 pump 会被
       * runningRef 挡掉；这里补一次，避免任务永远停在「等待上传」。 */
      if (tasksRef.current.some((task) => task.state === 'queued')) void pump()
    }
  }, [runTask])

  /* 切换目录或卸载：中止在途 XHR，清空队列；卸载时不 setState。 */
  useEffect(() => {
    return () => {
      generationRef.current += 1
      for (const controller of controllersRef.current.values()) controller.abort()
      controllersRef.current.clear()
      tasksRef.current = []
      refreshNeededRef.current = false
      if (mountedRef.current) setTasksState([])
    }
  }, [dir])

  const add = useCallback((files: File[]) => {
    if (!files.length) return
    const created: UploadTask[] = files.map((file) => {
      const tooLarge = file.size > MAX_UPLOAD_BYTES
      return {
        id: (seq.current += 1),
        name: file.name,
        file,
        state: tooLarge ? 'error' : 'queued',
        message: tooLarge ? '超过 512 MB 上限' : undefined,
      }
    })
    commit([...tasksRef.current, ...created])
    if (created.some((task) => task.state === 'queued')) void pump()
  }, [commit, pump])

  const pause = useCallback((id: number) => {
    const task = tasksRef.current.find((item) => item.id === id)
    if (!task || task.state !== 'uploading') return
    controllersRef.current.get(id)?.abort()
    update(id, {
      state: 'paused',
      message: '继续会从 0 重新上传（后端不支持断点续传）',
    })
  }, [update])

  const resume = useCallback((id: number) => {
    const task = tasksRef.current.find((item) => item.id === id)
    if (!task || task.state !== 'paused') return
    update(id, { state: 'queued', progress: undefined, message: undefined })
    void pump()
  }, [pump, update])

  const retry = useCallback((id: number) => {
    const task = tasksRef.current.find((item) => item.id === id)
    if (!task || task.state !== 'error') return
    if (task.file.size > MAX_UPLOAD_BYTES) {
      update(id, { state: 'error', progress: undefined, message: '超过 512 MB 上限' })
      return
    }
    update(id, { state: 'queued', progress: undefined, message: undefined })
    void pump()
  }, [pump, update])

  const prioritize = useCallback((id: number) => {
    const index = tasksRef.current.findIndex((task) => task.id === id && task.state === 'queued')
    if (index < 0) return
    const task = tasksRef.current[index]
    const rest = tasksRef.current.filter((item) => item.id !== id)
    const firstQueued = rest.findIndex((item) => item.state === 'queued')
    const insertAt = firstQueued < 0 ? rest.length : firstQueued
    commit([...rest.slice(0, insertAt), task, ...rest.slice(insertAt)])
    void pump()
  }, [commit, pump])

  const cancel = useCallback((id: number) => {
    const task = tasksRef.current.find((item) => item.id === id)
    if (!task) return
    if (task.state === 'uploading') controllersRef.current.get(id)?.abort()
    commit(tasksRef.current.filter((item) => item.id !== id))
    void pump()
  }, [commit, pump])

  const remove = cancel

  const overwrite = useCallback((id: number) => {
    const task = tasksRef.current.find((item) => item.id === id)
    if (!task || task.state !== 'conflict') return
    update(id, {
      state: 'queued',
      overwrite: true,
      progress: undefined,
      message: undefined,
    })
    void pump()
  }, [pump, update])

  const skip = useCallback((id: number) => {
    const task = tasksRef.current.find((item) => item.id === id)
    if (!task || task.state !== 'conflict') return
    update(id, { state: 'skipped', progress: undefined, message: undefined })
    void pump()
  }, [pump, update])

  const rename = useCallback((id: number, newName: string): string | null => {
    const task = tasksRef.current.find((item) => item.id === id)
    if (!task) return '任务不存在'
    if (task.state !== 'conflict') return '只有冲突任务可以重命名'
    const name = newName.trim()
    const invalid = invalidEntryName(name)
    if (invalid) return invalid
    update(id, {
      state: 'queued',
      targetName: name === task.name ? undefined : name,
      overwrite: false,
      progress: undefined,
      message: undefined,
    })
    void pump()
    return null
  }, [pump, update])

  const clearFinished = useCallback(() => {
    commit(tasksRef.current.filter(
      (task) => task.state !== 'done' && task.state !== 'skipped',
    ))
  }, [commit])

  return {
    tasks,
    active: tasks.some((task) => task.state === 'uploading'),
    add,
    pause,
    resume,
    retry,
    prioritize,
    cancel,
    remove,
    overwrite,
    skip,
    rename,
    clearFinished,
  }
}
