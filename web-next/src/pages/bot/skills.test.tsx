import { render, screen, within } from '@testing-library/react'
import { MemoryRouter } from 'react-router'
import { describe, expect, it } from 'vitest'
import { SkillsPanel } from './skills'

function renderPanel() {
  return render(
    <MemoryRouter>
      <SkillsPanel />
    </MemoryRouter>,
  )
}

describe('技能面板', () => {
  it('说明技能状态来自真实实现，并给出工具目录入口', () => {
    renderPanel()
    expect(screen.getByText('技能启用状态来自当前版本的真实实现；规划中的能力不会显示假开关。')).toBeInTheDocument()
    expect(screen.getAllByRole('link', { name: /查看工具目录/ }).every((link) => link.getAttribute('href') === '/bot?tab=abilities')).toBe(true)
    expect(screen.getByText(/不是占位开关/)).toBeInTheDocument()
  })

  it('技能面板展示真实可用能力，云电脑已启用', () => {
    renderPanel()
    expect(screen.getByRole('heading', { level: 2, name: '语音输入' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '朗读回答' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '固定运维工具' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '浏览器（云电脑内）' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { level: 2, name: '云电脑' })).toBeInTheDocument()
    const presetCard = screen.getByRole('heading', { level: 2, name: '指令预设' }).closest('li')!
    expect(within(presetCard).getByText('已启用')).toBeInTheDocument()
    expect(within(presetCard).getByText('把常用管理员指令保存为模板，在 Bot 编辑时载入；只填文本，不改变能力或上限。')).toBeInTheDocument()
    expect(within(presetCard).getByRole('link', { name: /管理预设/ })).toHaveAttribute('href', '/assistants/apps?tab=presets')
    const knowledgeCard = screen.getByRole('heading', { level: 2, name: '知识库' }).closest('li')!
    expect(within(knowledgeCard).getByText('已启用')).toBeInTheDocument()
    expect(within(knowledgeCard).getByRole('link', { name: /管理知识库/ })).toHaveAttribute('href', '/assistants/knowledge')
    const cloudCard = screen.getByRole('heading', { level: 2, name: '云电脑' }).closest('li')!
    expect(within(cloudCard).getByText('已启用')).toBeInTheDocument()
    expect(within(cloudCard).getByText('每用户一台隔离虚拟桌面；启动后浏览器在桌面内运行，点击/输入需逐次审批；支持多台电脑与启停。')).toBeInTheDocument()
    expect(within(cloudCard).getByRole('link', { name: /管理云电脑/ })).toHaveAttribute('href', '/assistants/apps?tab=computer')
    expect(screen.getAllByRole('link', { name: /查看工具目录/ }).some((link) => link.getAttribute('href') === '/bot?tab=abilities')).toBe(true)
    expect(screen.getByRole('link', { name: /管理定时任务/ })).toHaveAttribute('href', '/timers')
  })

  it('浏览器卡片在云电脑内运行，指向云电脑标签', () => {
    renderPanel()
    const browserCard = screen.getByRole('heading', { level: 2, name: '浏览器（云电脑内）' }).closest('li')!
    expect(within(browserCard).getByText('已启用')).toBeInTheDocument()
    expect(within(browserCard).getByText('在云电脑桌面内运行浏览器：只访问白名单域名，点击/输入工具每次调用需在对话里批准；工具允许与 Bot 授权在云电脑详情里管理。')).toBeInTheDocument()
    expect(within(browserCard).getByRole('link', { name: /打开云电脑/ })).toHaveAttribute('href', '/assistants/apps?tab=computer')
  })

  it('连接器卡片标记已启用，指向应用页的连接器标签', () => {
    renderPanel()
    const connectorCard = screen.getByRole('heading', { level: 2, name: '连接器（MCP）' }).closest('li')!
    expect(within(connectorCard).getByText('已启用')).toBeInTheDocument()
    expect(within(connectorCard).getByText('通过 MCP 接入外部工具服务。只读工具直接调用；可写入/未知风险工具每次调用需在对话里批准，且需先允许并授权给 Bot。')).toBeInTheDocument()
    expect(within(connectorCard).getByRole('link', { name: /管理连接器/ })).toHaveAttribute('href', '/assistants/apps?tab=connectors')
  })
})
