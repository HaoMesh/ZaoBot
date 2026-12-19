/* 执行动作：dryThenRun 的两步状态 + 失败步骤名。
 *
 * 用法（页面里的对话框/动作）：
 *   const action = useRunAction()
 *   const result = await action.run(() => runs.dryThenRun('image_pull', { image }))
 *   action.pending / action.stage / action.error / action.result
 *
 * 失败文案与 v1 一致：
 *   预演没通过 → 「预演没有通过，未改动系统。」+ failureText(run)
 *   执行失败   → 「执行失败。」+ failureText(run)
 * failureText 会给出失败的步骤名与原因，toast 与错误区共用这一份。 */

import { useCallback, useState } from 'react'
import { ApiError } from '@/lib/api'
import { failureText, type RunRecord, type RunResult } from '@/lib/runs'

export { failureText }
export type { RunRecord, RunResult }

export interface RunActionState {
  pending: boolean
  stage: 'dry' | 'run' | null
  error: string | null
  result: RunResult | null
}

const INITIAL: RunActionState = { pending: false, stage: null, error: null, result: null }

export function runFailureMessage(result: RunResult): string {
  const prefix = result.stage === 'dry' ? '预演没有通过，未改动系统。' : '执行失败。'
  return prefix + failureText(result.run)
}

export interface RunAction {
  state: RunActionState
  /** 执行一个返回 RunResult 的操作；失败时把失败步骤名放进 state.error。 */
  run: (work: () => Promise<RunResult>) => Promise<RunResult | null>
  reset: () => void
  setError: (message: string | null) => void
}

export function useRunAction(): RunAction {
  const [state, setState] = useState<RunActionState>(INITIAL)

  const reset = useCallback(() => setState(INITIAL), [])
  const setError = useCallback((message: string | null) => {
    setState((current) => ({ ...current, error: message }))
  }, [])

  const run = useCallback(async (work: () => Promise<RunResult>) => {
    setState({ pending: true, stage: null, error: null, result: null })
    try {
      const result = await work()
      const error = result.ok ? null : runFailureMessage(result)
      setState({ pending: false, stage: result.stage, error, result })
      return result
    } catch (error) {
      const message = error instanceof ApiError
        ? error.display
        : error instanceof Error
          ? error.message
          : String(error)
      setState({ pending: false, stage: null, error: message, result: null })
      return null
    }
  }, [])

  return { state, run, reset, setError }
}

export function RunActionError({ message, className }: { message: string | null; className?: string }) {
  if (!message) return null
  return (
    <p role="alert" className={className ?? 'text-sm text-danger'}>
      {message}
    </p>
  )
}