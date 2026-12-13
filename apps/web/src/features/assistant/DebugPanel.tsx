import { useQuery } from '@tanstack/react-query'
import { FileJson } from 'lucide-react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { queries } from '@/shared/api'
import type { LlmContextDebugResponse } from '@/shared/api/query'
import { CopyButton, ErrorState, LoadingState, ScreenState, Segmented } from '@/shared/ui'
import type { EvidenceBundle } from '@/shared/types'
import { ExecutionTimeline } from './ExecutionTimeline'

type DebugPanelProps = Readonly<{
  context: LlmContextDebugResponse | null
  contextError: string | null
  contextLoading: boolean
  evidence: EvidenceBundle | null
  executionId: string | null
}>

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
  const stages = executionQuery.data?.runtimeStageSummaries ?? evidence?.runtimeStageSummaries ?? []
  const systemPrompts = capturedSystemPrompts(context)
  const loading = executionQuery.isLoading || (tab !== 'timeline' && contextLoading)
  const visibleError = executionQuery.isError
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

      {loading && <LoadingState label={t('assistant.debugInspectorLoading')} />}
      {!loading && visibleError && (
        <ErrorState
          title={t('assistant.debugInspectorFailed')}
          onRetry={() => void executionQuery.refetch()}
          retrying={executionQuery.isFetching}
        />
      )}
      {!loading && !visibleError && !noExecutionSelected && tab === 'timeline' && (
        <ScreenState
          scenario={stages.length === 0 ? 'empty' : 'ready'}
          emptyText={t('assistant.mcpNoStageTelemetry')}
        >
          <ExecutionTimeline stages={stages} />
        </ScreenState>
      )}
      {!loading && !visibleError && tab === 'context' && (
        <div className="debug-context">
          {systemPrompts.map((prompt) => (
            <section key={prompt}>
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
