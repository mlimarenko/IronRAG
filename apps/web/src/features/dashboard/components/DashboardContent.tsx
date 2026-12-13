import { AlertCircle, ArrowUpRight, FileText } from 'lucide-react'
import type { TFunction } from 'i18next'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router-dom'

import { metaLine, formatNumber, formatRelative, formatDocumentSize } from '@/shared/format'
import {
  documentStatusLabel,
  graphStatusLabel,
  webIngestRunStateLabel,
} from '@/shared/lib/enumLabels'
import type { Locale } from '@/shared/types'
import { Badge, Button, Panel, Progress } from '@/shared/ui'

import type { dashboardAdapter } from '../model/dashboardAdapter'
import {
  dashboardFactMapPresentation,
  dashboardReadinessPresentation,
  dashboardWebRunTone,
} from '../model/dashboardAdapter'
import { StatusDistribution } from './StatusDistribution'

type DashboardData = ReturnType<typeof dashboardAdapter>

const LOCALIZED_ATTENTION_CODES = new Set([
  'bundle_assembly_failures',
  'failed_documents',
  'failed_rebuilds',
  'graph_coverage_gap',
  'queue_not_progressing',
  'retryable_document',
  'vector_index_gap',
])

function attentionText(
  code: string,
  field: 'title' | 'detail',
  t: TFunction,
  values: Record<string, number | string> = {},
): string {
  const localizedCode = LOCALIZED_ATTENTION_CODES.has(code) ? code : 'unknown'
  return t(`dashboard.attentionItem.${localizedCode}.${field}`, values)
}

function attentionCountFor(
  code: string,
  metrics: DashboardData['metrics'],
): Record<string, number> {
  if (code === 'failed_documents') return { count: metrics.failed }
  if (code === 'graph_coverage_gap')
    return { count: Math.max(0, metrics.ready - metrics.graphReady) }
  return {}
}

function AttentionLink({
  item,
  values,
  t,
}: Readonly<{
  item: {
    code: string
    routePath: string
    severity: 'info' | 'warning' | 'error'
  }
  values: Record<string, number | string>
  t: TFunction
}>) {
  return (
    <Link to={item.routePath} className={`attention-item attention-item--${item.severity}`}>
      <span>
        <AlertCircle size={16} />
      </span>
      <div>
        <strong>{attentionText(item.code, 'title', t, values)}</strong>
        <p>{attentionText(item.code, 'detail', t, values)}</p>
      </div>
      <ArrowUpRight size={15} />
    </Link>
  )
}

function AttentionMetric({
  attention,
  locale,
  t,
}: Readonly<{
  attention: DashboardData['attention']
  locale: Locale
  t: TFunction
}>) {
  const body = (
    <>
      <span>{t('dashboard.attention')}</span>
      <strong>{formatNumber(attention.length, locale)}</strong>
    </>
  )

  if (attention.length === 0) {
    return <div>{body}</div>
  }

  const only = attention.length === 1 ? attention[0] : undefined
  if (only) {
    return <Link to={only.routePath}>{body}</Link>
  }

  return (
    <a
      href="#dashboard-attention"
      aria-label={t('dashboard.attentionCount', { count: attention.length })}
      onClick={() => {
        document.getElementById('dashboard-attention')?.focus()
      }}
    >
      {body}
    </a>
  )
}

export function DashboardContent({
  data,
  locale,
}: Readonly<{ data: DashboardData; locale: Locale }>) {
  const { t } = useTranslation()
  const metrics = data.metrics
  const readiness = [
    { status: 'ready', count: metrics.ready },
    { status: 'processing', count: metrics.processing },
    { status: 'queued', count: metrics.queued },
    { status: 'paused', count: metrics.paused },
    { status: 'pending_materialization', count: metrics.pendingMaterialization },
    { status: 'failed', count: metrics.failed },
    { status: 'canceled', count: metrics.canceled },
    { status: 'empty', count: metrics.empty },
  ].map(({ status, count }) => ({
    status,
    count,
    label: status === 'ready' ? t('dashboard.readyForSearch') : documentStatusLabel(status, t),
    href: `/documents?status=${status}`,
  }))
  const notReady = metrics.total - metrics.ready
  const notReadyMetric = (
    <>
      <span>{t('dashboard.notReadyForSearch')}</span>
      <strong>{formatNumber(notReady, locale)}</strong>
    </>
  )
  const graphSegments = [
    {
      status: 'graphready',
      count: metrics.graphReady,
      label: t('dashboard.factMapCompleteDocuments'),
      href: '/documents?status=graphready',
    },
    {
      status: 'graphgap',
      count: metrics.ready - metrics.graphReady,
      label: t('dashboard.factMapLimitedDocuments'),
      href: '/documents?status=graphgap',
    },
  ]
  const graphBadge = dashboardFactMapPresentation(metrics.ready, data.graph.status)
  const attention = data.attention
  const lastWebRunTone = data.lastWebRun ? dashboardWebRunTone(data.lastWebRun.state) : null
  const graphStats: ReadonlyArray<readonly [string, number, boolean]> = [
    [t('dashboard.concepts'), data.graph.nodes, true],
    [t('dashboard.foundRelationships'), data.graph.edges, true],
    // The coverage row already states how many ready documents are graph-ready.
    // Repeating that same number under another label adds nothing; only a
    // different typed-fact count tells the operator something new.
    ...(data.graph.typedFactDocumentCount === metrics.graphReady
      ? []
      : [[t('dashboard.factDocsSimple'), data.graph.typedFactDocumentCount, false] as const]),
  ]

  return (
    <>
      <div className="dashboard-metrics">
        <Link to="/documents">
          <span>{t('dashboard.materials')}</span>
          <strong>{formatNumber(data.metrics.total, locale)}</strong>
          {metrics.readable !== metrics.ready && (
            <small>
              {t('dashboard.readableDocuments', { value: formatNumber(metrics.readable, locale) })}
            </small>
          )}
        </Link>
        {notReady > 0 ? (
          <Link to="/documents?status=notready">{notReadyMetric}</Link>
        ) : (
          <div>{notReadyMetric}</div>
        )}
        <AttentionMetric attention={attention} locale={locale} t={t} />
      </div>
      <div className="dashboard-grid">
        <Panel className="coverage-panel">
          <div className="panel-heading">
            <h2>{t('dashboard.memoryReadiness')}</h2>
            {graphBadge && <Badge tone={graphBadge.tone}>{t(graphBadge.labelKey)}</Badge>}
          </div>
          <div className="panel-body coverage-body">
            <StatusDistribution
              label={t('dashboard.answerReadiness')}
              hint={t('dashboard.readinessHint')}
              total={metrics.total}
              segments={readiness}
              emptyText={t('documents.noDocs')}
              locale={locale}
              shortcut={
                metrics.processing > 0 && metrics.queued > 0
                  ? {
                      href: '/documents?status=inflight',
                      label: t('dashboard.inFlightDocuments', {
                        value: formatNumber(metrics.processing + metrics.queued, locale),
                      }),
                    }
                  : undefined
              }
            />
            <StatusDistribution
              label={t('dashboard.graphReadiness')}
              hint={t('graph.coverageHint')}
              total={metrics.ready}
              segments={graphSegments}
              emptyText={t('dashboard.factMapNotAvailable')}
              locale={locale}
            />
            <details className="technical-details">
              <summary>
                <span>{t('dashboard.technicalDetails')}</span>
              </summary>
              {data.graph.status !== 'ready' && (
                <div className="technical-details__status">
                  <span>{t('dashboard.factMapStatus')}</span>
                  <strong>{graphStatusLabel(data.graph.status, t)}</strong>
                </div>
              )}
              <div className="coverage-stats">
                {graphStats.map(([label, value, canNavigate]) => {
                  const content = (
                    <>
                      <span>{label}</span>
                      <strong>{formatNumber(value, locale)}</strong>
                    </>
                  )
                  return canNavigate && value > 0 ? (
                    <Link to="/graph" key={label}>
                      {content}
                    </Link>
                  ) : (
                    <div key={label}>{content}</div>
                  )
                })}
              </div>
            </details>
          </div>
        </Panel>
        <Panel className="memory-status-panel">
          <div className="panel-heading">
            <h2>{t('dashboard.noticesTitle')}</h2>
          </div>
          <div className="attention-list" id="dashboard-attention" tabIndex={-1}>
            {attention.length > 0 ? (
              <section className="attention-section">
                {attention.map((item, index) => (
                  <AttentionLink
                    item={item}
                    values={attentionCountFor(item.code, data.metrics)}
                    t={t}
                    key={`${item.code}-${item.routePath}-${index}`}
                  />
                ))}
              </section>
            ) : (
              <div className="memory-status-ok">
                <span className="status-dot status-dot--ready" />
                <div>
                  <strong>{t('dashboard.noNotices')}</strong>
                </div>
              </div>
            )}
          </div>
          {data.lastWebRun && (
            <div className="web-run">
              <div>
                {lastWebRunTone === 'processing' && <span className="live-dot" />}
                {t('dashboard.webImport')}
              </div>
              <Badge tone={lastWebRunTone ?? undefined}>
                {webIngestRunStateLabel(data.lastWebRun.state, t)}
              </Badge>
              <strong className="web-run__counts">
                {formatNumber(data.lastWebRun.processed, locale)} {t('dashboard.processed')} ·{' '}
                {formatNumber(data.lastWebRun.queued, locale)} {t('dashboard.queued')}
              </strong>
              {data.lastWebRun.lastActivityAt && (
                <small>
                  {t('dashboard.lastActivity')}{' '}
                  {formatRelative(data.lastWebRun.lastActivityAt, locale, t('common.justNow'))}
                </small>
              )}
            </div>
          )}
        </Panel>
        {data.recentDocuments.length > 0 && (
          <Panel className="recent-panel">
            <div className="panel-heading">
              <h2>{t('dashboard.recent')}</h2>
              <Button size="sm" variant="ghost" asChild>
                <Link to="/documents">
                  {t('common.viewAll')}
                  <ArrowUpRight size={14} />
                </Link>
              </Button>
            </div>
            <div className="recent-docs">
              {data.recentDocuments.map((document) => {
                const readiness = dashboardReadinessPresentation(document.readiness)
                return (
                  <Link to={`/documents?documentId=${document.id}`} key={document.id}>
                    <span className="file-glyph">
                      <FileText size={15} />
                    </span>
                    <div>
                      <strong>{document.fileName ?? t('common.notAvailable')}</strong>
                      <small>
                        {metaLine(
                          formatDocumentSize(document.fileSize),
                          formatRelative(document.uploadedAt, locale, t('common.justNow')),
                        )}
                      </small>
                    </div>
                    {readiness.tone !== 'ready' && (
                      <Badge tone={readiness.tone}>{t(readiness.labelKey)}</Badge>
                    )}
                    {document.readiness === 'processing' && (
                      <Progress
                        value={document.progressPercent ?? 0}
                        label={t('dashboard.preparingForSearch')}
                      />
                    )}
                    {document.readiness === 'failed' && (
                      <small className="failure-text">
                        {t(
                          document.canRetry
                            ? 'dashboard.failedDocumentRetry'
                            : 'dashboard.failedDocumentReview',
                        )}
                      </small>
                    )}
                  </Link>
                )
              })}
            </div>
          </Panel>
        )}
      </div>
    </>
  )
}
