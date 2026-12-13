import { RefreshCw, X } from 'lucide-react'
import { useMemo } from 'react'
import type { TFunction } from 'i18next'
import { useTranslation } from 'react-i18next'

import { ASYNC_OPERATION_TERMINAL_STATES } from '@/shared/api'
import { DataGrid, type GridServiceColumn } from '@/shared/data-grid'
import {
  formatCostParts,
  formatUnpricedCalls,
  hasKnownCost,
  type CostSummary,
} from '@/shared/format'
import { screenPhase } from '@/shared/lib/screenPhase'
import type { DocumentItem, Locale } from '@/shared/types'
import { Button, DetailPopover, IconButton, Progress } from '@/shared/ui'

import type { useDocumentsListController } from './components/documents-page/useDocumentsListController'
import type { useDocumentsQueries } from './components/documents-page/useDocumentsQueries'
import { DocumentsFilterNotice } from './components/documents-page/DocumentsFilterNotice'
import {
  documentsEmptyMessageKey,
  PAGE_SIZE_OPTIONS,
  type useDocumentsPageUrlState,
} from './components/documents-page/documentsPageState'
import { canReprocessDocument } from './model/documentAdapter'
import { documentGridColumns, documentSelectedFacets } from './model/documentsGrid'

type Props = {
  canWrite: boolean
  documents: ReturnType<typeof useDocumentsQueries>
  list: ReturnType<typeof useDocumentsListController>
  locale: Locale
  url: ReturnType<typeof useDocumentsPageUrlState>
}

function selectAllMatchingLabel(t: TFunction, expanding: boolean, total: number | null): string {
  if (expanding) return t('documents.selectAllBannerExpanding')
  if (total == null) return t('documents.selectAllBannerActionUnknown')
  return t('documents.selectAllBannerAction', { total })
}

function documentReprocessColumn({
  t,
  onReprocess,
}: Readonly<{
  t: TFunction
  onReprocess: (documentId: string) => void
}>): GridServiceColumn<DocumentItem> {
  return {
    id: 'actions',
    label: t('documents.reprocess'),
    align: 'end',
    cell: (document) =>
      canReprocessDocument(document) ? (
        <IconButton label={t('documents.reprocess')} onClick={() => onReprocess(document.id)}>
          <RefreshCw size={16} />
        </IconButton>
      ) : null,
  }
}

export function DocumentList({ canWrite, documents, list, locale, url }: Readonly<Props>) {
  const { t } = useTranslation()
  const selectDoc = documents.selectDoc
  const reprocessableItems = documents.items.filter((document) => canReprocessDocument(document))

  const processingClockMs = documents.snapshotAt ? Date.parse(documents.snapshotAt) : Number.NaN

  const columns = useMemo(
    () =>
      documentGridColumns({
        locale,
        t,
        onOpen: (document) => selectDoc(document),
        processingClockMs,
      }),
    [processingClockMs, locale, selectDoc, t],
  )
  const selectedFacets = useMemo(
    () => documentSelectedFacets(url.gridState.filters, t, locale),
    [locale, t, url.gridState.filters],
  )
  const serviceColumns = useMemo<GridServiceColumn<DocumentItem>[]>(
    () =>
      canWrite
        ? [
            documentReprocessColumn({
              t,
              onReprocess: (documentId) => void list.reprocessDocument(documentId),
            }),
          ]
        : [],
    [canWrite, list, t],
  )

  const emptyMessage = t(
    documentsEmptyMessageKey({
      searchQuery: url.searchQuery,
      indexingBucket: url.indexingBucket,
      hasColumnFilters: Boolean(url.columnFilters),
    }),
  )
  const hasRows = documents.items.length > 0
  const phase = screenPhase({
    loading: documents.isLoading && !hasRows,
    failed: Boolean(documents.loadError) && !hasRows,
    empty: !hasRows,
  })
  const emptyIndex =
    url.indexingBucket !== null &&
    phase === 'empty' &&
    !documents.isScopePending &&
    !url.searchQuery &&
    !url.columnFilters &&
    !documents.pagination.canGoPrevious &&
    !documents.pagination.canGoNext

  return (
    <>
      <div className="cost-strip" role="group" aria-label={t('documents.expenses')}>
        <CostCell label={t('documents.costLibrary')} summary={documents.libraryCostSummary} />
        <span aria-hidden="true">·</span>
        <CostCell label={t('documents.costWorkspace')} summary={documents.workspaceCostSummary} />
      </div>
      {url.indexingBucket && (
        <DocumentsFilterNotice
          bucket={url.indexingBucket}
          canWrite={canWrite}
          onClear={() =>
            url.updateSearchParamState({
              status: null,
              documentId: null,
              ...(url.filters.pipeline_time?.length ? {} : { snapshotAt: null }),
            })
          }
          onSelectReprocessable={() =>
            list.setSelectedIds(new Set(reprocessableItems.map((document) => document.id)))
          }
          reprocessableCount={reprocessableItems.length}
          hasRows={hasRows && !documents.isScopePending}
          emptyText={emptyIndex ? emptyMessage : null}
        />
      )}
      {list.bulkProgress && (
        <BulkProgress progress={list.bulkProgress} onDismiss={() => list.setBulkRerun(null)} />
      )}
      {!documents.isScopePending && list.showSelectAllMatching && (
        <div className="select-all-banner">
          <span>{t('documents.selectAllBannerSelected', { count: list.selectedIds.size })}</span>
          <Button
            size="sm"
            disabled={list.expandingSelection}
            onClick={() => void list.selectAllMatching()}
          >
            {selectAllMatchingLabel(t, list.expandingSelection, documents.filteredTotal)}
          </Button>
        </div>
      )}
      {list.selectedIds.size > 0 && (
        <div className="bulk-bar">
          <strong>{t('common.selectedCount', { count: list.selectedIds.size })}</strong>
          {canWrite && (
            <>
              <Button size="sm" onClick={() => void list.handleBulkCancel()}>
                {t('documents.bulkCancel')}
              </Button>
              <Button
                size="sm"
                aria-label={t('documents.bulkRetry')}
                onClick={() => void list.handleBulkReprocess()}
              >
                {t('documents.retry')}
              </Button>
              <Button
                size="sm"
                variant="destructive"
                aria-label={t('documents.bulkDelete')}
                onClick={() => void list.handleBulkDelete()}
              >
                {t('common.delete')}
              </Button>
            </>
          )}
          <IconButton label={t('documents.clearSelection')} onClick={list.clearSelection}>
            <X size={15} />
          </IconButton>
        </div>
      )}
      {!emptyIndex && documents.pagination.paginationError && (
        <div className="inline-alert" role="alert">
          <span>{documents.pagination.paginationError}</span>
          <Button size="sm" onClick={documents.pagination.retryPagination}>
            {t('common.tryAgain')}
          </Button>
        </div>
      )}
      {!emptyIndex && (
        <DataGrid<DocumentItem>
          mode="remote"
          rows={documents.items}
          rowId={(document) => document.id}
          columns={columns}
          serviceColumns={serviceColumns}
          onOpenRow={selectDoc}
          selection={{
            mode: 'multiple',
            selectedIds: list.selectedIds,
            onToggle: (document) => list.toggleSelection(document.id),
            onToggleAll: (checked, rows) => list.toggleAllVisible(checked, rows),
            headerLabel: t('documents.selectAllVisible'),
            rowLabel: (document) =>
              t('documents.selectRow', { name: document.fileName ?? t('common.notAvailable') }),
          }}
          state={url.gridState}
          onStateChange={url.applyGridState}
          ariaLabel={t('documents.title')}
          searchPlaceholder={t('documents.searchPlaceholder')}
          emptyText={emptyMessage}
          noMatchText={emptyMessage}
          {...(phase === 'error' && documents.loadError
            ? { errorText: documents.loadError, onRetry: () => void documents.loadFirstPage() }
            : {})}
          pending={phase === 'loading' || documents.isScopePending}
          pageSizeOptions={PAGE_SIZE_OPTIONS}
          total={documents.isScopePending ? null : documents.filteredTotal}
          facets={selectedFacets}
          serverFacets={documents.serverFacets}
          pagination={{
            canPrevious: documents.pagination.canGoPrevious,
            canNext: documents.pagination.canGoNext,
            onPrevious: documents.pagination.goToPreviousPage,
            onNext: documents.pagination.goToNextPage,
            page: documents.pagination.currentPageNumber,
            pageTargets: documents.pagination.pageTargets,
            onPage: documents.pagination.goToPage,
            shown: hasRows
              ? {
                  from: documents.pagination.visibleRangeStart,
                  to: documents.pagination.visibleRangeEnd,
                }
              : null,
          }}
        />
      )}
    </>
  )
}

function CostCell({ label, summary }: Readonly<{ label: string; summary: CostSummary | null }>) {
  const { t, i18n } = useTranslation()
  const unknownLabel = t(
    summary?.costCoverage === 'unknown' ? 'documents.costUnknown' : 'common.notAvailable',
  )
  const updatingLabel = t('documents.costUpdating')
  const reconciling = summary?.costRollupFreshness === 'reconciling'
  const formatted = reconciling
    ? updatingLabel
    : formatCostParts(
        summary,
        unknownLabel,
        (count) => formatUnpricedCalls(count, t, i18n.language),
        i18n.language,
      ).amount
  const amount = (
    <>
      <span>{label}</span> <strong>{formatted}</strong>
    </>
  )
  if (!hasKnownCost(summary)) {
    return <span className="cost-strip__item">{amount}</span>
  }
  const unpricedCount = summary.unpricedProviderCallCount ?? 0
  const unpricedSuffix =
    unpricedCount > 0 ? ` · ${formatUnpricedCalls(unpricedCount, t, i18n.language)}` : ''
  const exact = `${label}: ${summary.totalCost} ${summary.currencyCode}${unpricedSuffix}`
  return (
    <DetailPopover
      hint={exact}
      aria-label={label}
      className="cost-strip__detail"
      trigger={
        <button type="button" className="cost-strip__item">
          {amount}
        </button>
      }
    >
      {exact}
    </DetailPopover>
  )
}

function BulkProgress({
  progress,
  onDismiss,
}: Readonly<{
  progress: NonNullable<ReturnType<typeof useDocumentsListController>['bulkProgress']>
  onDismiss: () => void
}>) {
  const { t } = useTranslation()
  const settled = progress.completed + progress.failed
  const done = ASYNC_OPERATION_TERMINAL_STATES.has(progress.status)
  const bulkLabel = done
    ? {
        delete: t('documents.bulkDeleteDone', { total: progress.total }),
        reprocess:
          progress.status !== 'ready'
            ? t('documents.bulkReprocessFailed')
            : t('documents.bulkRerunDone', { total: progress.total }),
      }
    : {
        delete: t('documents.bulkDeleteInFlight', { settled, total: progress.total }),
        reprocess: t('documents.bulkRerunInFlight', { settled, total: progress.total }),
      }
  const detail =
    progress.failureReason ??
    (progress.failed > 0
      ? t('documents.bulkRerunFailedCount', { count: progress.failed })
      : undefined)
  return (
    <div className="bulk-progress">
      <div>
        <strong>{bulkLabel[progress.kind]}</strong>
        {detail && <small>{detail}</small>}
      </div>
      {!done && (
        <Progress
          value={progress.total ? (settled / progress.total) * 100 : 0}
          label={t('documents.pipeline')}
        />
      )}
      {done && (
        <Button size="sm" variant="ghost" onClick={onDismiss}>
          {t('documents.bulkRerunDismiss')}
        </Button>
      )}
    </div>
  )
}
