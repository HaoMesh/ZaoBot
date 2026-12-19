/* Bot 页「设置」页签：模型账号 + 预算。
 *
 * 复用设置页的 ModelsSection / AgentSection，保存行为不变；
 * AgentSection 的「去配置模型」不再跳到设置页签，而是滚到本页顶部的模型账号。 */

import { AgentSection } from '@/components/settings/agent-section'
import { ModelsSection } from '@/components/settings/models-section'

export const AGENT_MODELS_ANCHOR = 'agent-settings-models'

export function AgentSettingsTab() {
  function scrollToModels() {
    document.getElementById(AGENT_MODELS_ANCHOR)?.scrollIntoView?.({ behavior: 'smooth', block: 'start' })
  }

  return (
    <div className="flex min-w-0 flex-col gap-6">
      <section
        id={AGENT_MODELS_ANCHOR}
        aria-labelledby="agent-settings-models-title"
        className="flex min-w-0 scroll-mt-4 flex-col gap-3"
      >
        <div className="flex min-w-0 flex-col gap-0.5">
          <h2 id="agent-settings-models-title">模型账号</h2>
          <p className="text-sm text-ink-3">
            Bot 的全部能力来自这里配置的模型。Key 加密存储，界面只显示后四位。
          </p>
        </div>
        <ModelsSection />
      </section>

      <section
        aria-labelledby="agent-settings-budget-title"
        className="flex min-w-0 flex-col gap-3"
      >
        <div className="flex min-w-0 flex-col gap-0.5">
          <h2 id="agent-settings-budget-title">预算</h2>
          <p className="text-sm text-ink-3">默认模型、步数与保留期；保存后下一次对话生效。</p>
        </div>
        <AgentSection onConfigureModels={scrollToModels} />
      </section>
    </div>
  )
}