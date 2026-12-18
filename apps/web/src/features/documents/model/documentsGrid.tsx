import type { TFunction } from 'i18next'
import { FileCode2, FileSpreadsheet, FileText, Globe2 } from 'lucide-react'

import type { DocumentColumnFilters, DocumentFacetColumn } from '@/shared/api'
import {
  gridFacetKey,
  GridRowOpen,
  numberFacet,
  textFacet,
  type GridColumn,
  type GridFacetOption,
  type GridState,
} from '@/shared/data-grid'
import { createDateFormatter, formatDocumentSize } from '@/shared/format'
import { documentStatusLabel } from '@/shared/lib/enumLabels'
import { Tooltip } from '@/shared/Tooltip'
import type { DocumentItem, Locale } from '@/shared/types'
import { Badge } from '@/shared/ui'

import { getDocumentSourceFormat, getDocumentProcessingDurationMs } from './documentAdapter'

/**
 * The documents grid columns. Ids are the server's own vocabulary — the
 * `DocumentListSortKey`, the `DocumentFacetColumn` and the `status`/`filters`
 * parameter names all agree on `uploaded_at`, `file_name`, `file_type`,
 * `file_size`, `status`, `cost`, `pipeline_time`, `finished_at` — so a column
 * id maps to a facet request and a server sort without a lookup table that
 * could drift.
 */
export type DocumentGridColumnId = DocumentFacetColumn

/** A scalar document cell or facet value: a string, a number, or the null bucket. */
type GridScalar = string | number | null

/**
 * Which `DocumentColumnFilters` key a grid column id writes to. Every value the
 * grid stores is decoded from its typed facet key, so a null bucket stays a
 * real null and a decimal cost string keeps every digit it arrived with.
 */
const COLUMN_FILTER_FIELD: Record<DocumentGridColumnId, keyof DocumentColumnFilters> = {
  uploaded_at: 'uploadedAt',
  file_name: 'fileName',
  file_type: 'fileType',
  file_size: 'fileSize',
  status: 'status',
  cost: 'cost',
  pipeline_time: 'pipelineTime',
  finished_at: 'finishedAt',
}

export const documentFacetDecoders = {
  file_name: textFacet,
  file_type: textFacet,
  file_size: numberFacet,
  uploaded_at: textFacet,
  status: textFacet,
  cost: textFacet,
  pipeline_time: numberFacet,
  finished_at: textFacet,
} satisfies Record<DocumentGridColumnId, (key: string) => GridScalar>

export const DOCUMENT_GRID_COLUMNS = Object.keys(documentFacetDecoders) as DocumentGridColumnId[]
export const DOCUMENT_ACTIONS_COLUMN_ID = 'actions'
export const DOCUMENT_GRID_PREFERENCE_COLUMNS = [
  ...DOCUMENT_GRID_COLUMNS,
  DOCUMENT_ACTIONS_COLUMN_ID,
] as const

/** Grid filter selection -> the typed per-column filters the list and facet endpoints take. */
export function documentsColumnFilters(
  filters: GridState['filters'],
): DocumentColumnFilters | undefined {
  const entries = DOCUMENT_GRID_COLUMNS.flatMap((column) => {
    const keys = filters[column]
    return keys?.length
      ? [[COLUMN_FILTER_FIELD[column], keys.map((key) => documentFacetDecoders[column](key))]]
      : []
  })
  return entries.length ? Object.fromEntries(entries) : undefined
}

/** One duration label shared by row cells and facet options. */
function formatDurationMs(ms: number): string {
  if (!Number.isFinite(ms)) return '—'
  const totalSeconds = Math.floor(ms / 1000)
  const minutes = Math.floor(totalSeconds / 60)
  const seconds = totalSeconds % 60
  const minutePart = minutes ? `${minutes}m ` : ''
  return `${minutePart}${seconds}s`
}

function documentFacetLabeler(t: TFunction, locale: Locale) {
  let dateFormatter: Intl.DateTimeFormat | undefined
  return (column: DocumentGridColumnId, value: GridScalar): string => {
    if (value === null) return ''
    switch (column) {
      case 'status':
        return documentStatusLabel(String(value), t)
      case 'file_size':
        return formatDocumentSize(Number(value))
      case 'cost':
        return `$${value}`
      case 'pipeline_time':
        return formatDurationMs(Number(value))
      case 'uploaded_at':
      case 'finished_at':
        dateFormatter ??= createDateFormatter(locale, {
          year: 'numeric',
          month: '2-digit',
          day: '2-digit',
          hour: '2-digit',
          minute: '2-digit',
        })
        return dateFormatter.format(new Date(String(value)))
      default:
        return String(value)
    }
  }
}

/** Server facet rows -> typed grid options. The key is derived here, never trusted from the wire. */
export function documentFacetOptions(
  column: DocumentGridColumnId,
  values: ReadonlyArray<{ value: GridScalar; count: number }>,
  t: TFunction,
  locale: Locale,
): GridFacetOption[] {
  const label = documentFacetLabeler(t, locale)
  return values.map(({ value, count }) => ({
    key: gridFacetKey(value),
    value,
    label: label(column, value),
    count,
  }))
}

/**
 * Options for the active filters of a column, so the toolbar chip reads the
 * same translated/formatted label the menu offered. Counts are unknown here —
 * a chip is not a menu, and no number is printed for it.
 */
export function documentSelectedFacets(
  filters: GridState['filters'],
  t: TFunction,
  locale: Locale,
): Record<string, GridFacetOption[]> {
  const result: Record<string, GridFacetOption[]> = {}
  const label = documentFacetLabeler(t, locale)
  for (const columnId of DOCUMENT_GRID_COLUMNS) {
    const keys = filters[columnId]
    if (!keys?.length) continue
    result[columnId] = keys.map((key) => {
      const value = documentFacetDecoders[columnId](key)
      return {
        key,
        value,
        label: label(columnId, value),
        count: -1,
      }
    })
  }
  return result
}

export interface DocumentGridColumnOptions {
  locale: Locale
  t: TFunction
  /** Open the inspector for a row; wired to the name cell's button. */
  onOpen: (document: DocumentItem) => void
  /**
   * The server snapshot clock, shared by the displayed duration and the
   * full-dataset sort and facets. It advances on an explicit refresh.
   */
  processingClockMs: number
}

function documentFileIcon(document: DocumentItem) {
  if (document.sourceKind === 'web_page') return <Globe2 size={15} aria-hidden="true" />
  const sourceFormat = getDocumentSourceFormat(document)
  if (['csv', 'tsv', 'xls', 'xlsx'].includes(sourceFormat)) {
    return <FileSpreadsheet size={15} aria-hidden="true" />
  }
  if (['yaml', 'yml', 'json', 'js', 'ts', 'py', 'rs', 'code', 'plain'].includes(sourceFormat)) {
    return <FileCode2 size={15} aria-hidden="true" />
  }
  return <FileText size={15} aria-hidden="true" />
}

export function documentGridColumns({
  locale,
  t,
  onOpen,
  processingClockMs,
}: DocumentGridColumnOptions): GridColumn<DocumentItem>[] {
  const label = documentFacetLabeler(t, locale)
  const tooltipDateFormatter = createDateFormatter(locale)
  return [
    {
      id: 'file_name',
      label: t('common.name'),
      width: 204,
      value: (document) => document.fileName,
      cell: (document) => (
        <GridRowOpen onOpen={() => onOpen(document)}>
          {documentFileIcon(document)}
          <span className="cell-title">
            <strong>{document.fileName ?? t('common.notAvailable')}</strong>
            {document.externalKey !== document.fileName && <small>{document.externalKey}</small>}
          </span>
        </GridRowOpen>
      ),
    },
    {
      id: 'file_type',
      label: t('documents.type'),
      width: 140,
      value: (document) => document.fileType,
      displayText: (document) => document.fileType ?? '—',
    },
    {
      id: 'file_size',
      label: t('documents.size'),
      align: 'end',
      width: 124,
      value: (document) => document.fileSize,
      displayText: (document) =>
        document.fileSize == null ? '—' : label('file_size', document.fileSize),
    },
    {
      id: 'uploaded_at',
      label: t('documents.uploaded'),
      width: 190,
      value: (document) => document.uploadedAt,
      cell: (document) => (
        <Tooltip content={tooltipDateFormatter.format(new Date(document.uploadedAt))}>
          <time dateTime={document.uploadedAt} tabIndex={0}>
            {label('uploaded_at', document.uploadedAt)}
          </time>
        </Tooltip>
      ),
      displayText: (document) => label('uploaded_at', document.uploadedAt),
    },
    {
      id: 'status',
      label: t('common.status'),
      width: 150,
      value: (document) => document.status,
      cell: (document) => {
        const label = documentStatusLabel(document.status, t)
        const badge = <Badge tone={document.status}>{label}</Badge>
        const graphFailure = document.status === 'ready' && document.failureNotice
        if (document.status !== 'failed' && !graphFailure) return badge

        return (
          <GridRowOpen
            className="document-error-details"
            hint={document.failureNotice?.summary ?? t('common.details')}
            label={`${label}: ${graphFailure ? graphFailure.title : t('common.details')} · ${document.fileName ?? t('common.notAvailable')}`}
            onOpen={() => onOpen(document)}
          >
            {graphFailure ? <Badge tone="warning">{graphFailure.title}</Badge> : badge}
          </GridRowOpen>
        )
      },
      displayText: (document) => documentStatusLabel(document.status, t),
    },
    {
      id: 'cost',
      label: t('documents.cost'),
      align: 'end',
      width: 156,
      value: (document) => document.cost,
      displayText: (document) => {
        if (document.cost != null) return label('cost', document.cost)
        // While the owning rollup reconciles the backend withholds the cost;
        // name that state instead of a bare dash that reads as "no cost".
        return document.costRollupFreshness === 'reconciling' ? t('documents.costUpdating') : '—'
      },
    },
    {
      id: 'pipeline_time',
      label: t('documents.pipelineTime'),
      align: 'end',
      width: 180,
      value: (document) => getDocumentProcessingDurationMs(document, processingClockMs),
      displayText: (document) => {
        const duration = getDocumentProcessingDurationMs(document, processingClockMs)
        if (duration == null) return '—'
        return formatDurationMs(duration)
      },
    },
    {
      id: 'finished_at',
      label: t('documents.finished'),
      width: 190,
      value: (document) => document.processingFinishedAt ?? null,
      displayText: (document) =>
        document.processingFinishedAt ? label('finished_at', document.processingFinishedAt) : '—',
    },
  ]
}
