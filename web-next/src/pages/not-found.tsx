import { Link } from 'react-router'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Button } from '@/components/ui/button'

export function NotFoundPage() {
  return (
    <Card className="max-w-[640px]">
      <CardHeader>
        <CardTitle>页面不存在</CardTitle>
        <CardDescription>地址没有对应的页面</CardDescription>
      </CardHeader>
      <CardContent>
        <Button variant="outline" size="sm" asChild>
          <Link to="/">回到概览</Link>
        </Button>
      </CardContent>
    </Card>
  )
}
