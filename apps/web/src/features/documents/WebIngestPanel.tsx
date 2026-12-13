import { ChevronDown, ExternalLink, Link2, RefreshCw, SquareX } from 'lucide-react'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApp } from '@/shared/contexts/app-context'
import { formatRelative } from '@/shared/format'
import {
  ActionGroup,
  Badge,
  CopyButton,
  ErrorState,
  IconButton,
  LoadingState,
  NoticeState,
  Panel,
} from '@/shared/ui'
import { webIngestModeLabel, webIngestRunStateLabel } from '@/shared/lib/enumLabels'
import { isHttpUrl } from '@/shared/lib/httpUrl'
import type { WebIngestController } from './components/documents-page/useWebIngestController'
import { WebIngestDialog } from './components/documents-page/WebIngestDialog'
import { WebRunDetails } from './components/documents-page/WebRunDetails'
import { TERMINAL_RUN_STATES } from './components/documents-page/documentsPageState'

export function WebIngestPanel({
  controller,
  canWrite,
  refreshing,
  failed,
}: Readonly<{
  controller: WebIngestController
  canWrite: boolean
  refreshing: boolean
  failed: boolean
}>) {
  const { t } = useTranslation()
  const { locale } = useApp()
  const [expanded, setExpanded] = useState<string | null>(null)
  const hasRuns = controller.webRuns.length > 0
  return (
    <>
      {failed && (
        <ErrorState
          title={t('documents.webRunsLoadFailed')}
          onRetry={controller.refreshWebRuns}
          retrying={refreshing}
        />
      )}
      {!hasRuns && !failed && refreshing && <LoadingState />}
      {!hasRuns && !failed && !refreshing && (
        <NoticeState
          icon={<Link2 size={26} aria-hidden="true" />}
          title={t('documents.noWebRuns')}
          description={canWrite ? t('documents.noWebRunsDesc') : undefined}
        />
      )}
      {hasRuns && (
        <div className="web-run-list">
          {controller.webRuns.map((run) => {
            const open = expanded === run.runId
            const active = !TERMINAL_RUN_STATES.has(run.runState)
            return (
              <Panel className={`run-card ${open ? 'is-expanded' : ''}`} key={run.runId}>
                <div className="run-card__heading">
                  <button
                    type="button"
                    aria-expanded={open}
                    onClick={() => setExpanded(open ? null : run.runId)}
                  >
                    <span className="run-card__url">
                      <strong>{run.seedUrl}</strong>
                      <ChevronDown size={16} aria-hidden="true" />
                    </span>
                    <span className="run-card__meta">
                      <Badge tone={runTone(run.runState)}>
                        {webIngestRunStateLabel(run.runState, t)}
                      </Badge>
                      {run.lastActivityAt && (
                        <time dateTime={run.lastActivityAt}>
                          {formatRelative(run.lastActivityAt, locale, t('common.justNow'))}
                        </time>
                      )}
                      {active && !open && (
                        <span>
                          {t('documents.pageStateLabels.processed')}:{' '}
                          {run.counts.processed.toLocaleString(locale)}
                        </span>
                      )}
                    </span>
                    {open && (
                      <span className="run-card__limits">
                        {webIngestModeLabel(run.mode, t)}
                        {run.mode === 'recursive_crawl' && (
                          <>
                            {' '}
                            · {t('documents.maxDepth')} {run.maxDepth} · {t('documents.maxPages')}{' '}
                            {run.maxPages.toLocaleString(locale)}
                          </>
                        )}
                      </span>
                    )}
                  </button>
                  <ActionGroup role="group" aria-label={run.seedUrl}>
                    {isHttpUrl(run.seedUrl) && (
                      <IconButton asChild label={t('documents.openRunUrl')}>
                        <a href={run.seedUrl} target="_blank" rel="noopener noreferrer">
                          <ExternalLink aria-hidden="true" />
                        </a>
                      </IconButton>
                    )}
                    <CopyButton value={run.seedUrl} label={t('documents.copyUrl')} iconOnly />
                    {canWrite && (
                      <IconButton
                        onClick={() => controller.reuseRun(run)}
                        label={t('documents.reuseRunSettings')}
                      >
                        <RefreshCw size={14} />
                      </IconButton>
                    )}
                    {canWrite && active && (
                      <IconButton
                        onClick={() => void controller.cancelRun(run.runId)}
                        label={t('documents.cancelRun')}
                      >
                        <SquareX size={14} />
                      </IconButton>
                    )}
                  </ActionGroup>
                </div>
                {open && <WebRunDetails run={run} />}
              </Panel>
            )
          })}
        </div>
      )}
      {controller.addLinkOpen && <WebIngestDialog controller={controller} />}
    </>
  )
}

function runTone(state: string) {
  if (state === 'completed') return 'ready'
  if (state === 'failed') return 'failed'
  if (state === 'canceled') return 'canceled'
  if (state === 'completed_partial') return 'warning'
  return 'processing'
}
