import type { UseQueryResult } from '@tanstack/react-query'
import { Alert, AlertAction, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { Button } from '@/components/ui/button'
import { Skeleton } from '@/components/ui/skeleton'
import { ApiError } from '@/lib/api'

export function errorText(error: unknown): string {
  if (error instanceof ApiError) return error.display
  if (error instanceof Error) return error.message
  return String(error)
}

/** 首次加载：骨架；刷新失败：保留旧数据并在上方显示一条 warn 提示；首次失败：就地错误 + 重试。 */
export function ResourceView<T>({
  query,
  skeleton,
  children,
}: {
  query: UseQueryResult<T>
  skeleton?: React.ReactNode
  children: (data: T) => React.ReactNode
}) {
  if (query.data === undefined && query.isPending) {
    return <>{skeleton ?? <Skeleton className="h-24 w-full" />}</>
  }

  const hasData = query.data !== undefined
  return (
    <div className="flex flex-col gap-3">
      {query.isError && hasData ? (
        <Alert variant="warning" className="mx-4 mt-4">
          <AlertTitle>刷新失败，显示的是上次的数据</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
        </Alert>
      ) : null}
      {query.isError && !hasData ? (
        <Alert variant="destructive" className="m-4">
          <AlertTitle>加载失败</AlertTitle>
          <AlertDescription>{errorText(query.error)}</AlertDescription>
          <AlertAction>
            <Button size="sm" variant="outline" onClick={() => void query.refetch()}>
              重试
            </Button>
          </AlertAction>
        </Alert>
      ) : null}
      {hasData ? children(query.data as T) : null}
    </div>
  )
}