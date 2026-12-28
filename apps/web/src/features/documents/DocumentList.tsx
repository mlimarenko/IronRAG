import { RefreshCw, X } from 'lucide-react'
import { useCallback, useMemo, useState } from 'react'
import type { TFunction } from 'i18next'
import { useTranslation } from 'react-i18next'

import { DataGrid, type GridServiceColumn, type TableColumnPreferences } from '@/shared/data-grid'
import {
  formatCostParts,
  formatUnpricedCalls,
  hasKnownCost,
  type CostSummary,
} from '@/shared/format'
import { screenPhase } from '@/shared/lib/screenPhase'
import type { DocumentItem, Locale } from '@/shared/types'
import { Button, ConfirmDialog, DetailPopover, IconButton } from '@/shared/ui'

import type { useDocumentsListController } from './components/documents-page/useDocumentsListController'
import type { useDocumentsQueries } from './components/documents-page/useDocumentsQueries'
import { DocumentsFilterNotice } from './components/documents-page/DocumentsFilterNotice'
import {
  documentsEmptyMessageKey,
  PAGE_SIZE_OPTIONS,
  type useDocumentsPageUrlState,
} from './components/documents-page/documentsPageState'
import { canReprocessDocument } from './model/documentAdapter'
import {
  DOCUMENT_ACTIONS_COLUMN_ID,
  documentGridColumns,
  documentSelectedFacets,
} from './model/documentsGrid'

type Props = {
  canWrite: boolean
  columnPreferences: TableColumnPreferences
  documents: ReturnType<typeof useDocumentsQueries>
  fallbackFocus: () => HTMLElement | null
  list: ReturnType<typeof useDocumentsListController>
  locale: Locale
  onColumnPreferencesChange: (next: TableColumnPreferences) => void
  onOpenDocument: (document: DocumentItem) => void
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
  pendingIds,
}: Readonly<{
  t: TFunction
  onReprocess: (documentId: string) => void
  pendingIds: ReadonlySet<string>
}>): GridServiceColumn<DocumentItem> {
  return {
    id: DOCUMENT_ACTIONS_COLUMN_ID,
    label: t('documents.reprocess'),
    align: 'end',
    width: 176,
    cell: (document) =>
      canReprocessDocument(document) ? (
        <IconButton
          label={t('documents.reprocess')}
          aria-label={`${t('documents.reprocess')} · ${document.fileName ?? t('common.notAvailable')}`}
          aria-disabled={pendingIds.has(document.id)}
          onClick={pendingIds.has(document.id) ? undefined : () => onReprocess(document.id)}
        >
          <RefreshCw size={16} />
        </IconButton>
      ) : null,
  }
}

export function DocumentList({
  canWrite,
  columnPreferences,
  documents,
  fallbackFocus,
  list,
  locale,
  onColumnPreferencesChange,
  onOpenDocument,
  url,
}: Readonly<Props>) {
  const { t } = useTranslation()
  const selectDoc = onOpenDocument
  const [deleteSelection, setDeleteSelection] = useState<ReadonlySet<string> | null>(null)
  const selectionBar = useCallback(
    (bar: HTMLDivElement | null) => () => {
      if (bar?.contains(document.activeElement)) fallbackFocus()?.focus()
    },
    [fallbackFocus],
  )
  const selectionPending =
    list.expandingSelection || [...list.pendingIds].some((id) => list.selectedIds.has(id))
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
              pendingIds: list.pendingIds,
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
        <div className="bulk-bar" ref={selectionBar}>
          <strong>{t('common.selectedCount', { count: list.selectedIds.size })}</strong>
          {canWrite && (
            <>
              <Button
                size="sm"
                aria-disabled={selectionPending}
                onClick={selectionPending ? undefined : list.handleBulkCancel}
              >
                {t('documents.bulkCancel')}
              </Button>
              <Button
                size="sm"
                aria-label={t('documents.bulkRetry')}
                aria-disabled={selectionPending}
                onClick={selectionPending ? undefined : list.handleBulkReprocess}
              >
                {t('documents.retry')}
              </Button>
              <Button
                size="sm"
                variant="destructive"
                aria-label={t('documents.bulkDelete')}
                disabled={selectionPending}
                onClick={() => setDeleteSelection(list.selectedIds)}
              >
                {t('common.delete')}
              </Button>
              {deleteSelection === list.selectedIds && (
                <ConfirmDialog
                  label={t('documents.bulkDelete')}
                  action={t('common.delete')}
                  description={t('documents.confirmBulkDelete', { count: deleteSelection.size })}
                  pending={selectionPending}
                  fallbackFocus={fallbackFocus}
                  onClose={() => {
                    if (!list.isSelectionPending()) setDeleteSelection(null)
                  }}
                  onConfirm={() => void list.handleBulkDelete()}
                />
              )}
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
          columnPreferences={columnPreferences}
          onColumnPreferencesChange={onColumnPreferencesChange}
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
