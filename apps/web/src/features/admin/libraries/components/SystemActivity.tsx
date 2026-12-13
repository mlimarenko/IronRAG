import { type ReactNode, useId } from 'react'
import { Link } from 'react-router-dom'
import { useTranslation } from 'react-i18next'
import {
  CheckCheck,
  ChevronRight,
  Clock3,
  CircleAlert,
  FileText,
  Layers,
  ListChecks,
  Network,
} from 'lucide-react'
import type { TFunction } from 'i18next'

import type {
  IngestActivityLibraryResponse,
  IngestActivityResponse,
  IngestActivityStageResponse,
} from '@/shared/api/generated'
import { Button } from '@/shared/ui'
import { humanizeDocumentStage } from '@/shared/lib/document-processing'
import { useIngestActivity } from '../api/useIngestActivity'

const VISIBLE_LIBRARIES = 3

type StageVisual = Readonly<{
  icon: typeof Network
  label: string
}>

function stageVisual(stage: string, t: TFunction): StageVisual {
  switch (stage) {
    case 'extract_graph':
      return { icon: Network, label: t('admin.activity.stages.graph') }
    case 'text':
    case 'extract_content':
    case 'prepare_structure':
    case 'chunk_content':
      return { icon: FileText, label: t('admin.activity.stages.text') }
    case 'embed_chunk':
      return { icon: Layers, label: t('admin.activity.stages.vectors') }
    case 'extract_technical_facts':
      return { icon: ListChecks, label: t('admin.activity.stages.facts') }
    case 'finalizing':
      return { icon: CheckCheck, label: t('admin.activity.stages.finalizing') }
    default:
      return {
        icon: Clock3,
        label: humanizeDocumentStage(stage, t) ?? t('admin.activity.stages.other'),
      }
  }
}

function groupStage(stage: string): string {
  if (stage === 'extract_content' || stage === 'prepare_structure' || stage === 'chunk_content') {
    return 'text'
  }
  return stage
}

/** Collapses raw pipeline stages into the five operator-facing categories. */
function groupedStages(stages: IngestActivityStageResponse[]): IngestActivityStageResponse[] {
  const grouped = new Map<string, number>()
  for (const stage of stages) {
    const group = groupStage(stage.stage)
    grouped.set(group, (grouped.get(group) ?? 0) + stage.count)
  }
  return [...grouped.entries()]
    .map(([stage, count]) => ({ stage, count }))
    .sort((left, right) => right.count - left.count || left.stage.localeCompare(right.stage))
}

function StageChips({
  stages,
  t,
}: Readonly<{ stages: IngestActivityStageResponse[]; t: TFunction }>) {
  if (stages.length === 0) return null
  return (
    <span className="system-activity__stages">
      {groupedStages(stages).map((stage) => {
        const visual = stageVisual(stage.stage, t)
        const Icon = visual.icon
        return (
          <span className="system-activity__stage" key={stage.stage}>
            <Icon size={13} aria-hidden="true" />
            <span>{visual.label}</span>
            <strong>{stage.count}</strong>
          </span>
        )
      })}
    </span>
  )
}

function formatClock(totalSeconds: number): string {
  const seconds = Math.max(0, Math.round(totalSeconds))
  const hours = Math.floor(seconds / 3600)
  const minutes = Math.floor((seconds % 3600) / 60)
  const rest = seconds % 60
  const pad = (value: number) => String(value).padStart(2, '0')
  return hours > 0 ? `${hours}:${pad(minutes)}:${pad(rest)}` : `${minutes}:${pad(rest)}`
}

function ActivityLibraryRow({
  library,
  t,
  formatNumber,
}: Readonly<{
  library: IngestActivityLibraryResponse
  t: TFunction
  formatNumber: (value: number) => string
}>) {
  const countsId = useId()
  const counts = [
    ['admin.activity.runningCount', library.running],
    ['admin.activity.queuedCount', library.queued],
    ['admin.activity.pausedCount', library.paused],
  ] as const

  return (
    <Link
      className="system-activity__library"
      to={`/admin/queue?libraryId=${library.libraryId}`}
      aria-label={t('admin.activity.openQueue', { name: library.libraryName })}
      aria-describedby={countsId}
    >
      <span className="system-activity__library-name">{library.libraryName}</span>
      <span className="system-activity__library-stages">
        <StageChips stages={library.stages} t={t} />
      </span>
      <span className="system-activity__library-counts" id={countsId}>
        {counts
          .filter(([, count]) => count > 0)
          .map(([key, count]) => t(key, { value: formatNumber(count) }))
          .join(' · ')}
      </span>
      <ChevronRight size={14} aria-hidden="true" />
    </Link>
  )
}

function ActivityBody({
  activity,
  t,
  formatNumber,
  stale,
}: Readonly<{
  activity: IngestActivityResponse
  t: TFunction
  formatNumber: (value: number) => string
  stale: boolean
}>) {
  const idle = activity.running + activity.queued + activity.paused === 0
  const total = activity.running + activity.queued + activity.paused
  const updatedAt = new Date(activity.generatedAt)
  const updatedLabel = Number.isNaN(updatedAt.getTime())
    ? null
    : updatedAt.toLocaleTimeString(undefined, {
        hour: '2-digit',
        minute: '2-digit',
        second: '2-digit',
      })

  if (idle) {
    return (
      <div className="system-activity__idle">
        <CheckCheck size={16} aria-hidden="true" />
        <div>
          <strong>{t('admin.activity.emptyTitle')}</strong>
          <span>
            {t('admin.activity.emptyBody', {
              completed: formatNumber(activity.completedLast15Minutes),
              failed: formatNumber(activity.failedLast15Minutes),
            })}
          </span>
        </div>
      </div>
    )
  }

  const oldestQueuedSeconds = activity.oldestQueuedSeconds
  const averageSeconds = activity.averageSecondsLast15Minutes
  const runningShare = (activity.running / total) * 100
  const pausedShare = (activity.paused / total) * 100
  const queuedShare = (activity.queued / total) * 100

  return (
    <>
      <p className="system-activity__headline">
        <strong>{t('admin.activity.runningCount', { value: activity.running })}</strong>
        <span aria-hidden="true">·</span>
        <span>{t('admin.activity.queuedCount', { value: activity.queued })}</span>
        {activity.paused > 0 && (
          <>
            <span aria-hidden="true">·</span>
            <span>{t('admin.activity.pausedCount', { value: activity.paused })}</span>
          </>
        )}
      </p>

      <div
        className="system-activity__bar"
        role="img"
        aria-label={t('admin.activity.queueBar', {
          running: activity.running,
          queued: activity.queued,
          paused: activity.paused,
        })}
      >
        <span
          className="system-activity__bar-running"
          style={{ width: `${runningShare}%` }}
          aria-hidden="true"
        />
        <span
          className="system-activity__bar-paused"
          style={{ width: `${pausedShare}%` }}
          aria-hidden="true"
        />
        <span
          className="system-activity__bar-queued"
          style={{ width: `${queuedShare}%` }}
          aria-hidden="true"
        />
      </div>

      <div className="system-activity__meta">
        <StageChips stages={activity.stages} t={t} />
        <span className="system-activity__metrics">
          {oldestQueuedSeconds != null && activity.queued > 0 && (
            <span
              className={
                oldestQueuedSeconds >= 300
                  ? 'system-activity__metric is-warning'
                  : 'system-activity__metric'
              }
            >
              {t('admin.activity.oldestWait')} <strong>{formatClock(oldestQueuedSeconds)}</strong>
            </span>
          )}
          <span className="system-activity__metric">
            {t('admin.activity.completed')}{' '}
            <strong>{formatNumber(activity.completedLast15Minutes)}</strong>
          </span>
          <span
            className={
              activity.failedLast15Minutes > 0
                ? 'system-activity__metric is-failed'
                : 'system-activity__metric'
            }
          >
            {t('admin.activity.failed')}{' '}
            <strong>{formatNumber(activity.failedLast15Minutes)}</strong>
          </span>
          {averageSeconds != null && (
            <span className="system-activity__metric">
              {t('admin.activity.average')} <strong>{formatClock(averageSeconds)}</strong>
            </span>
          )}
          {stale && (
            <span className="system-activity__metric is-warning">{t('admin.activity.stale')}</span>
          )}
        </span>
      </div>

      {activity.libraries.length > 0 && (
        <div className="system-activity__libraries">
          {activity.libraries.slice(0, VISIBLE_LIBRARIES).map((library) => (
            <ActivityLibraryRow
              key={library.libraryId}
              library={library}
              t={t}
              formatNumber={formatNumber}
            />
          ))}
          {activity.libraries.length > VISIBLE_LIBRARIES && (
            <Link className="system-activity__more" to="/admin/queue">
              {t('admin.activity.moreLibraries', {
                value: activity.libraries.length - VISIBLE_LIBRARIES,
              })}
            </Link>
          )}
        </div>
      )}

      {updatedLabel && (
        <span className="system-activity__updated">
          {t('admin.activity.updated', { time: updatedLabel })}
        </span>
      )}
    </>
  )
}

export function SystemActivity() {
  const { t, i18n } = useTranslation()
  const activity = useIngestActivity()
  const formatNumber = (value: number) => new Intl.NumberFormat(i18n.language).format(value)
  const hasData = Boolean(activity.data)

  let body: ReactNode = null
  if (activity.isLoading && !hasData) {
    body = <output className="system-activity__placeholder">{t('admin.activity.loading')}</output>
  } else if (activity.isError && !hasData) {
    body = (
      <output className="system-activity__error">
        <CircleAlert size={15} aria-hidden="true" />
        <span>{t('admin.activity.error')}</span>
        <Button size="sm" variant="ghost" onClick={() => void activity.refetch()}>
          {t('admin.activity.retry')}
        </Button>
      </output>
    )
  } else if (activity.data) {
    body = (
      <ActivityBody
        activity={activity.data}
        t={t}
        formatNumber={formatNumber}
        stale={activity.isError}
      />
    )
  }

  return (
    <section className="system-activity" aria-label={t('admin.activity.title')}>
      <header className="system-activity__header">
        <span
          className={
            activity.data?.running ? 'system-activity__dot is-live' : 'system-activity__dot'
          }
          aria-hidden="true"
        />
        <h2>{t('admin.activity.title')}</h2>
        <Link className="system-activity__all" to="/admin/queue">
          {t('admin.activity.allQueue')}
        </Link>
      </header>

      {body}
    </section>
  )
}
