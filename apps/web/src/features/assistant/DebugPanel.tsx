import { useQuery } from '@tanstack/react-query'
import { Braces, Clock3, FileJson, LoaderCircle } from 'lucide-react'
import { useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { queries } from '@/shared/api'
import type { LlmContextDebugResponse } from '@/shared/api/query'
import { humanizeToken } from '@/shared/lib/enumLabels'
import { errorMessage } from '@/shared/lib/errorMessage'
import { CopyButton, ScreenState, Segmented } from '@/shared/ui'
import type { EvidenceBundle } from '@/shared/types'

type DebugPanelProps = Readonly<{
  context: LlmContextDebugResponse | null
  contextError: string | null
  contextLoading: boolean
  evidence: EvidenceBundle | null
  executionId: string | null
}>

function formatDuration(durationMs: number | null | undefined): string {
  if (durationMs == null) return '—'
  if (durationMs < 1000) return `${Math.round(durationMs)} ms`
  return `${(durationMs / 1000).toFixed(1)} s`
}

// The debug snapshot stores the messages actually sent to the provider. A
// system message is captured evidence; the current library template is not.
function capturedSystemPrompts(context: LlmContextDebugResponse | null): string[] {
  if (!context) return []
  const seen = new Set<string>()
  const prompts: string[] = []
  for (const iteration of context.iterations) {
    for (const message of iteration.requestMessages) {
      const content = message.role === 'system' ? message.content?.trim() : undefined
      if (!content || seen.has(content)) continue
      seen.add(content)
      prompts.push(content)
    }
  }
  return prompts
}

export function DebugPanel({
  context,
  contextError,
  contextLoading,
  evidence,
  executionId,
}: DebugPanelProps) {
  const { t } = useTranslation()
  const [tab, setTab] = useState('timeline')
  const executionQuery = useQuery({
    ...queries.getQueryExecutionOptions({ path: { executionId: executionId ?? '' } }),
    enabled: Boolean(executionId),
  })
  const stages = useMemo(
    () =>
      executionQuery.data?.runtimeStageSummaries.map((stage) => ({
        stage: t(`assistant.runtimeStageLabels.${stage.stageKind}`, {
          defaultValue: stage.stageLabel || humanizeToken(stage.stageKind),
        }),
        time: formatDuration(stage.durationMs),
      })) ??
      evidence?.runtimeSummary?.stages.map((stage) => ({
        stage: t(`assistant.runtimeStageLabels.${stage.stage}`, {
          defaultValue: humanizeToken(stage.stage),
        }),
        time: formatDuration(stage.durationMs),
      })) ??
      [],
    [evidence?.runtimeSummary?.stages, executionQuery.data?.runtimeStageSummaries, t],
  )
  const systemPrompts = capturedSystemPrompts(context)
  const loading = executionQuery.isLoading || (tab !== 'timeline' && contextLoading)
  const visibleError = executionQuery.error
    ? errorMessage(executionQuery.error, t('assistant.llmContextUnavailable'))
    : null
  const noExecutionSelected = !executionId && tab !== 'context'
  const contextMissing = tab === 'context' && !contextLoading && !contextError && !context

  return (
    <div className="debug-panel">
      <div className="debug-panel__ref">
        {executionId ? (
          <span className="debug-execution-id">
            {t('assistant.execution')} · {executionId.slice(0, 8)}
            <CopyButton value={executionId} label={t('common.copy')} />
          </span>
        ) : (
          <span>{t('assistant.debugInspectorNoContext')}</span>
        )}
      </div>
      <Segmented
        value={tab}
        onChange={setTab}
        label={t('assistant.debug')}
        items={[
          { value: 'timeline', label: t('assistant.timeline') },
          { value: 'context', label: t('assistant.context') },
          { value: 'raw', label: t('assistant.raw') },
        ]}
      />

      {loading && (
        <div className="state-card" aria-live="polite">
          <LoaderCircle className="spin" size={18} />
          <div>{t('assistant.debugInspectorLoading')}</div>
        </div>
      )}
      {!loading && visibleError && (
        <div className="state-card state-card--error" role="alert">
          <div>{visibleError}</div>
        </div>
      )}
      {!loading && !visibleError && !noExecutionSelected && tab === 'timeline' && (
        <ScreenState
          scenario={stages.length === 0 ? 'empty' : 'ready'}
          emptyText={t('assistant.mcpNoStageTelemetry')}
        >
          <div className="debug-timeline">
            {stages.map((stage, index) => {
              const Icon = index % 2 === 0 ? Clock3 : Braces
              return (
                <div key={`${stage.stage}-${index}`}>
                  <Icon size={14} />
                  <span>{stage.stage}</span>
                  <strong>{stage.time}</strong>
                </div>
              )
            })}
          </div>
        </ScreenState>
      )}
      {!loading && !visibleError && tab === 'context' && (
        <div className="debug-context">
          {systemPrompts.map((prompt, index) => (
            <section key={`captured-system-${index}`}>
              <span>{t('assistant.systemPrompt')}</span>
              <pre>{prompt}</pre>
            </section>
          ))}
          {contextError && (
            <section>
              <span>{t('assistant.context')}</span>
              <pre>{contextError}</pre>
            </section>
          )}
          {context?.question && (
            <section>
              <span>{t('assistant.debugQuestion')}</span>
              <pre>{context.question}</pre>
            </section>
          )}
          {context?.iterations.map((iteration) => (
            <section key={iteration.iteration}>
              <span>
                {t('assistant.iteration')} {iteration.iteration} · {iteration.modelName}
              </span>
              <pre>{JSON.stringify(iteration.requestMessages, null, 2)}</pre>
            </section>
          ))}
        </div>
      )}
      {!loading && !visibleError && contextMissing && (
        <ScreenState
          scenario="empty"
          emptyText={
            executionId ? t('assistant.llmContextUnavailable') : t('assistant.debugInspectorEmpty')
          }
        >
          {null}
        </ScreenState>
      )}
      {!loading && !visibleError && !noExecutionSelected && tab === 'raw' && (
        <div className="debug-context">
          <section>
            <span>
              <FileJson size={12} /> {t('assistant.raw')}
            </span>
            <pre className="raw-json">
              {JSON.stringify(
                {
                  execution: executionQuery.data ?? null,
                  llmContext: context,
                },
                null,
                2,
              )}
            </pre>
          </section>
        </div>
      )}
      {!loading && !visibleError && noExecutionSelected && (
        <ScreenState scenario="empty" emptyText={t('assistant.debugInspectorEmpty')}>
          {null}
        </ScreenState>
      )}
    </div>
  )
}
