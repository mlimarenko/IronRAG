import { Plus } from 'lucide-react'
import { useCallback, useMemo, useRef, useState } from 'react'
import type { SetStateAction } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router-dom'
import { toast } from 'sonner'

import type { AdminLibrarySortKey, AdminLibrarySortOrder } from '@/shared/api/generated'
import { useApp } from '@/shared/contexts/app-context'
import {
  DataGrid,
  GRID_PAGE_SIZES,
  parseGridFilters,
  parseGridSort,
  serializeGridFilters,
  type GridState,
} from '@/shared/data-grid'
import { useQueuedSearchParams } from '@/shared/hooks/useQueuedSearchParams'
import { formatCostParts, formatUnpricedCalls } from '@/shared/format'
import { mapCatalogLibrary } from '@/shared/lib/library'
import { Button, ConfirmDialog, PageHeader } from '@/shared/ui'
import {
  type CreateLibraryInput,
  useAdminLibrariesQuery,
  useDebouncedValue,
  useLibraryAdminMutations,
  useLibraryFacets,
} from '@/features/admin/libraries/api/useLibrariesAdmin'
import { CreateLibraryDialog } from '@/features/admin/libraries/components/CreateLibraryDialog'
import { LibraryInspector } from '@/features/admin/libraries/components/LibraryInspector'
import { SystemActivity } from '@/features/admin/libraries/components/SystemActivity'
import {
  SnapshotExportDialog,
  SnapshotRestoreDialog,
} from '@/features/admin/libraries/components/SnapshotDialogs'
import {
  type AdminLibraryRow,
  type LibrarySettingsDraft,
} from '@/features/admin/libraries/model/librariesAdapter'
import {
  librariesColumnFilters,
  libraryActionsColumn,
  libraryFacetDecoders,
  libraryGridColumns,
  librarySelectedFacets,
} from '@/features/admin/libraries/model/librariesGrid'
import { deriveLibrarySearch } from '@/features/admin/libraries/model/librariesSearch'
import { useAdminBreadcrumb } from './useAdminBreadcrumb'

const SEARCH_DEBOUNCE_MS = 300

function gridStateFromUrl(params: URLSearchParams): GridState {
  const page = Number(params.get('page'))
  const pageSize = Number(params.get('pageSize'))
  return {
    search: params.get('q') ?? '',
    sort: parseGridSort(params.get('sort'), libraryFacetDecoders),
    filters: parseGridFilters(params.get('filters'), libraryFacetDecoders),
    page: Number.isSafeInteger(page) && page > 0 ? page : 1,
    pageSize: GRID_PAGE_SIZES.includes(pageSize) ? pageSize : 50,
  }
}

function sortParams(sort: GridState['sort']): {
  sortBy: AdminLibrarySortKey
  sortOrder: AdminLibrarySortOrder
} {
  if (!sort) return { sortBy: 'library', sortOrder: 'asc' }
  return {
    sortBy: sort.columnId as AdminLibrarySortKey,
    sortOrder: sort.direction,
  }
}

export default function LibrariesAdmin() {
  const { t, i18n } = useTranslation()
  const adminBreadcrumb = useAdminBreadcrumb()
  const navigate = useNavigate()
  const { locale, activeWorkspace, setActiveLibrary, refreshSession, beginSelectionWrite } =
    useApp()
  const [searchParams, setSearchParams] = useQueuedSearchParams()
  const gridState = useMemo(() => gridStateFromUrl(searchParams), [searchParams])
  const setGridState = useCallback(
    (update: SetStateAction<GridState>) => {
      setSearchParams(
        (params) => {
          const current = gridStateFromUrl(params)
          const next = typeof update === 'function' ? update(current) : update
          const set = (key: string, value: string | null) => {
            if (value) params.set(key, value)
            else params.delete(key)
          }
          set('q', next.search)
          set('sort', next.sort ? `${next.sort.columnId}:${next.sort.direction}` : null)
          set('filters', serializeGridFilters(next.filters))
          set('page', next.page > 1 ? String(next.page) : null)
          set('pageSize', next.pageSize !== 50 ? String(next.pageSize) : null)
          return params
        },
        { replace: false },
      )
    },
    [setSearchParams],
  )
  const [selected, setSelected] = useState<AdminLibraryRow | null>(null)
  const [createOpen, setCreateOpen] = useState(false)
  const createRef = useRef<HTMLButtonElement>(null)
  const searchRef = useRef<HTMLInputElement>(null)
  const focusList = () => searchRef.current ?? createRef.current
  const [backupTarget, setBackupTarget] = useState<AdminLibraryRow | null>(null)
  const [restoreTarget, setRestoreTarget] = useState<AdminLibraryRow | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<AdminLibraryRow | null>(null)

  const debouncedSearch = useDebouncedValue(gridState.search, SEARCH_DEBOUNCE_MS)
  const filters = useMemo(() => librariesColumnFilters(gridState.filters), [gridState.filters])
  // One derivation owns the literal text search, its Intl-normalized spelling and
  // the typed hints over the non-text columns, so the list and every facet
  // request agree on the whole-table search without a keyword dictionary.
  const derivation = useMemo(
    () => deriveLibrarySearch(debouncedSearch, locale, t),
    [debouncedSearch, locale, t],
  )
  const { sortBy, sortOrder } = sortParams(gridState.sort)
  const offset = (gridState.page - 1) * gridState.pageSize

  const librariesQuery = useAdminLibrariesQuery({
    search: derivation.search,
    normalizedSearch: derivation.normalizedSearch,
    hints: derivation.hints,
    filters,
    sortBy,
    sortOrder,
    offset,
    limit: gridState.pageSize,
  })
  const mutations = useLibraryAdminMutations()
  const deletingId = mutations.deleteLibrary.isPending
    ? mutations.deleteLibrary.variables.libraryId
    : null
  const { loadLibrary } = mutations
  const data = librariesQuery.data
  const unknownCostLabel = t('common.costUnknown')
  const formatNumber = (value: number) => new Intl.NumberFormat(i18n.language).format(value)
  const aggregateCost = data
    ? formatCostParts(
        data.aggregateCostSummary
          ? { ...data.aggregateCostSummary, costRollupFreshness: 'current' }
          : null,
        unknownCostLabel,
        (count) => formatUnpricedCalls(count, t, i18n.language),
        i18n.language,
      )
    : null

  const facets = useLibraryFacets({
    enabled: Boolean(data),
    locale,
    scope: {
      search: derivation.search,
      normalizedSearch: derivation.normalizedSearch,
      hints: derivation.hints,
      filters,
    },
    t,
  })

  const columns = useMemo(
    () => libraryGridColumns({ t, locale, onOpen: (row) => setSelected(row) }),
    [locale, t],
  )
  const selectedFacets = useMemo(
    () => librarySelectedFacets(gridState.filters, t, locale),
    [gridState.filters, locale, t],
  )

  const openDocuments = useCallback(
    async (row: AdminLibraryRow) => {
      const write = beginSelectionWrite()
      try {
        const library = await loadLibrary(row.id)
        if (!write.selectionIsCurrent()) return
        const selected = await setActiveLibrary(
          mapCatalogLibrary(library, locale),
          write.selectionIsCurrent,
        )
        if (!write.identityIsCurrent()) return
        if (!selected) {
          if (write.selectionIsCurrent()) toast.error(t('admin.libraries.openDocumentsFailed'))
          return
        }
        await navigate('/documents')
      } catch {
        if (write.selectionIsCurrent()) toast.error(t('admin.libraries.openDocumentsFailed'))
      }
    },
    [beginSelectionWrite, loadLibrary, locale, navigate, setActiveLibrary, t],
  )

  const refreshAfterWrite = useCallback(() => {
    void refreshSession().catch(() => toast.warning(t('admin.libraries.refreshFailed')))
  }, [refreshSession, t])

  const saveSettings = useCallback(
    async (libraryId: string, draft: LibrarySettingsDraft) => {
      await mutations.saveSettings.mutateAsync({ libraryId, draft })
      refreshAfterWrite()
    },
    [mutations.saveSettings, refreshAfterWrite],
  )

  const createLibrary = useCallback(
    async (input: CreateLibraryInput) => {
      // Capture the shell before the POST. The create can answer after a
      // sign-out or a sign-in, and that answer belongs to nobody on screen: it
      // must not select a library in whoever's shell is showing next.
      const write = beginSelectionWrite()
      const created = await mutations.createLibrary.mutateAsync(input)
      if (!write.identityIsCurrent()) return
      // Creation is confirmed from here on. Selection is a separate outcome:
      // the created library's workspace may not be in this shell, or the reader
      // may have moved to another workspace while the POST ran.
      const selected =
        write.selectionIsCurrent() &&
        (await setActiveLibrary(mapCatalogLibrary(created, locale), write.selectionIsCurrent))
      if (!selected && write.identityIsCurrent()) {
        toast.success(t('admin.libraries.create.createdNotSelected'))
      }
    },
    [beginSelectionWrite, locale, mutations.createLibrary, setActiveLibrary, t],
  )

  const deleteLibrary = useCallback(
    async (row: AdminLibraryRow) => {
      try {
        await mutations.deleteLibrary.mutateAsync({
          libraryId: row.id,
          workspaceId: row.workspace.id,
        })
        toast.success(t('admin.libraries.deleteCompleted', { count: 1 }))
        setSelected((current) => (current?.id === row.id ? null : current))
        refreshAfterWrite()
      } catch {
        toast.error(t('admin.libraries.deleteFailed'))
      }
    },
    [mutations.deleteLibrary, refreshAfterWrite, t],
  )

  const serviceColumns = useMemo(
    () => [
      libraryActionsColumn({
        t,
        onOpen: openDocuments,
        onBackup: setBackupTarget,
        onRestore: setRestoreTarget,
        onDelete: setDeleteTarget,
        deleting: mutations.deleteLibrary.isPending,
      }),
    ],
    [mutations.deleteLibrary.isPending, openDocuments, t],
  )

  const totalCount = data?.totalCount ?? 0
  const hasRows = (data?.items.length ?? 0) > 0
  const canNext = hasRows && offset + (data?.items.length ?? 0) < totalCount
  const loadFailed = librariesQuery.isError && !data
  const pending =
    librariesQuery.isLoading || librariesQuery.isFetching || gridState.search !== debouncedSearch

  return (
    <div className="table-page">
      <PageHeader
        eyebrow={adminBreadcrumb}
        title={t('admin.librariesTitle')}
        actions={
          <Button ref={createRef} variant="default" onClick={() => setCreateOpen(true)}>
            <Plus size={15} />
            {t('admin.libraries.create.action')}
          </Button>
        }
      />

      {(totalCount > 0 || filters || debouncedSearch.trim()) && <SystemActivity />}

      {data && totalCount > 0 && (
        <div className="metric-grid admin-metrics">
          <div className="metric-card">
            <span>{t('admin.libraries.workspaces')}</span>
            <strong>{formatNumber(data.facets.workspaceCount)}</strong>
            <small>{t('admin.libraries.settings.filteredScope')}</small>
          </div>
          <div className="metric-card">
            <span>{t('admin.librariesTitle')}</span>
            <strong>{formatNumber(data.totalCount)}</strong>
            <small>
              {t('admin.libraries.settings.readinessSummary', {
                ready: formatNumber(data.facets.readyCount),
                blocked: formatNumber(Math.max(0, data.totalCount - data.facets.readyCount)),
              })}
            </small>
          </div>
          <div className="metric-card">
            <span>{t('admin.libraries.totalCost')}</span>
            <strong>{aggregateCost?.amount ?? unknownCostLabel}</strong>
            <small className="metric-card__details">
              {aggregateCost?.note && <span>{aggregateCost.note}</span>}
              <span>
                {data.aggregateCostSummary
                  ? t('admin.libraries.settings.providerCallsSummary', {
                      count: formatNumber(data.aggregateCostSummary.providerCallCount),
                    })
                  : t('common.notAvailable')}
              </span>
            </small>
          </div>
        </div>
      )}

      <DataGrid<AdminLibraryRow>
        mode="remote"
        rows={data?.items ?? []}
        rowId={(row) => row.id}
        columns={columns}
        serviceColumns={serviceColumns}
        state={gridState}
        onStateChange={setGridState}
        ariaLabel={t('admin.librariesTitle')}
        searchPlaceholder={t('admin.libraries.searchPlaceholder')}
        searchRef={searchRef}
        emptyText={t('admin.libraries.empty')}
        noMatchText={t('admin.libraries.noMatches')}
        pending={pending}
        total={data?.totalCount ?? null}
        facets={selectedFacets}
        serverFacets={facets.serverFacets}
        pagination={{
          canPrevious: gridState.page > 1,
          canNext,
          onPrevious: () =>
            setGridState((state) => ({ ...state, page: Math.max(1, state.page - 1) })),
          onNext: () => setGridState((state) => ({ ...state, page: state.page + 1 })),
          shown: hasRows ? { from: offset + 1, to: offset + (data?.items.length ?? 0) } : null,
        }}
        {...(loadFailed
          ? {
              errorText: t('admin.libraries.loadFailed'),
              onRetry: () => void librariesQuery.refetch(),
            }
          : {})}
      />

      {createOpen && (
        <CreateLibraryDialog
          open
          onOpenChange={(open) => !open && setCreateOpen(false)}
          defaultWorkspaceId={activeWorkspace?.id ?? null}
          onCreate={createLibrary}
        />
      )}
      {selected && (
        <LibraryInspector
          key={selected.id}
          row={selected}
          saving={mutations.saveSettings.isPending}
          deletingId={deletingId}
          onClose={() => setSelected(null)}
          fallbackFocus={focusList}
          onOpenDocuments={openDocuments}
          onBackup={setBackupTarget}
          onRestore={setRestoreTarget}
          onDelete={setDeleteTarget}
          onSave={saveSettings}
        />
      )}
      {deleteTarget && (
        <ConfirmDialog
          label={t('admin.libraries.settings.deleteTitle')}
          action={t('common.delete')}
          description={t('admin.libraries.settings.deleteConfirm', {
            name: deleteTarget.displayName,
          })}
          disabled={mutations.deleteLibrary.isPending || mutations.saveSettings.isPending}
          fallbackFocus={() => (totalCount > 1 ? focusList() : createRef.current)}
          onClose={() => setDeleteTarget(null)}
          onConfirm={() => {
            setDeleteTarget(null)
            void deleteLibrary(deleteTarget)
          }}
        />
      )}
      {backupTarget && (
        <SnapshotExportDialog
          row={backupTarget}
          open
          onOpenChange={(open) => !open && setBackupTarget(null)}
        />
      )}
      {restoreTarget && (
        <SnapshotRestoreDialog
          row={restoreTarget}
          open
          busy={mutations.restoreSnapshot.isPending}
          onOpenChange={(open) => !open && setRestoreTarget(null)}
          onRestore={async (input) => {
            await mutations.restoreSnapshot.mutateAsync(input)
            setSelected(null)
            refreshAfterWrite()
          }}
        />
      )}
    </div>
  )
}
