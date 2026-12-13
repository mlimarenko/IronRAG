import { Download } from 'lucide-react'
import { useCallback, useMemo } from 'react'
import type { SetStateAction } from 'react'
import { useTranslation } from 'react-i18next'

import { Checkbox, Select } from '@/components/ui'
import {
  DataGrid,
  GRID_PAGE_SIZES,
  parseGridFilters,
  parseGridSort,
  serializeGridFilters,
  useGridCursor,
  type GridState,
} from '@/shared/data-grid'
import { useApp } from '@/shared/contexts/app-context'
import { useQueuedSearchParams } from '@/shared/hooks/useQueuedSearchParams'
import { downloadBlob } from '@/shared/lib/downloadBlob'
import { Button, PageHeader } from '@/shared/ui'

import {
  useAuditEvents,
  useAuditFacets,
  useAuditSelectedValues,
  type AuditScope,
} from './audit/api'
import {
  auditColumnFilters,
  auditFacetDecoders,
  auditGridColumns,
  auditSelectedFacets,
  type AuditEvent,
} from './audit/model'
import { useAdminBreadcrumb } from './useAdminBreadcrumb'

const DEFAULT_PAGE_SIZE = 50

function auditGridState(params: URLSearchParams): GridState {
  const rawSize = Number(params.get('pageSize'))
  return {
    search: params.get('q') ?? '',
    sort: parseGridSort(params.get('sort'), auditFacetDecoders),
    filters: parseGridFilters(params.get('filters'), auditFacetDecoders),
    page: 1,
    pageSize: GRID_PAGE_SIZES.includes(rawSize) ? rawSize : DEFAULT_PAGE_SIZE,
  }
}

function exportEvents(events: readonly AuditEvent[]) {
  const headings = ['createdAt', 'actionKind', 'actor', 'surfaceKind', 'resultKind', 'message']
  const escape = (value: string) => `"${value.replaceAll('"', '""')}"`
  const rows = events.map((event) =>
    [
      event.createdAt,
      event.actionKind,
      event.actor,
      event.surfaceKind,
      event.resultKind,
      event.redactedMessage,
    ]
      .map(escape)
      .join(','),
  )
  const blob = new Blob([[headings.join(','), ...rows].join('\n')], { type: 'text/csv' })
  downloadBlob(blob, 'audit-events.csv')
}

export default function AuditAdmin() {
  const { t } = useTranslation()
  const adminBreadcrumb = useAdminBreadcrumb()
  const { libraries, locale, workspaces } = useApp()
  const [params, setParams] = useQueuedSearchParams()

  const workspaceId = params.get('workspaceId') ?? ''
  const libraryId = params.get('libraryId') ?? ''
  const internal = params.get('internal') === '1'
  const includeAssistant = params.get('assistant') !== '0'

  const gridState = useMemo(() => auditGridState(params), [params])
  const pageSize = gridState.pageSize

  const scope = useMemo<AuditScope>(
    () => ({
      workspaceId,
      libraryId,
      internal,
      includeAssistant,
      filters: auditColumnFilters(gridState.filters),
      search: gridState.search,
      sort: gridState.sort,
      limit: pageSize,
    }),
    [
      gridState.filters,
      gridState.search,
      gridState.sort,
      includeAssistant,
      internal,
      libraryId,
      pageSize,
      workspaceId,
    ],
  )

  const { cursor, navigation } = useGridCursor(JSON.stringify([scope, locale]))
  const auditQuery = useAuditEvents(scope, cursor, t, locale)
  const { serverFacets } = useAuditFacets(scope, true, locale, t)
  const { pending: selectedPending, resolveLabel } = useAuditSelectedValues(
    scope,
    gridState.filters,
    locale,
    t,
  )

  const visibleLibraries = workspaceId
    ? libraries.filter((library) => library.workspaceId === workspaceId)
    : libraries
  const items = auditQuery.data?.items ?? []
  const total = auditQuery.data?.total ?? null
  const pending = auditQuery.isLoading || auditQuery.isPlaceholderData || selectedPending

  const applyGridState = useCallback(
    (update: SetStateAction<GridState>) => {
      setParams((nextParams) => {
        const next = typeof update === 'function' ? update(auditGridState(nextParams)) : update
        const put = (key: string, value: string | null) => {
          if (value == null || value === '') nextParams.delete(key)
          else nextParams.set(key, value)
        }
        put('q', next.search)
        put('sort', next.sort ? `${next.sort.columnId}:${next.sort.direction}` : null)
        put('filters', serializeGridFilters(next.filters))
        put('pageSize', next.pageSize === DEFAULT_PAGE_SIZE ? null : String(next.pageSize))
        return nextParams
      })
    },
    [setParams],
  )
  const updateParam = useCallback(
    (key: string, value: string) => {
      setParams((next) => {
        if (value) next.set(key, value)
        else next.delete(key)
        return next
      })
    },
    [setParams],
  )
  const updateWorkspace = useCallback(
    (value: string) => {
      setParams((next) => {
        if (value) next.set('workspaceId', value)
        else next.delete('workspaceId')
        next.delete('libraryId')
        return next
      })
    },
    [setParams],
  )

  const columns = useMemo(
    () => auditGridColumns({ locale, t, showInternal: internal, showAssistant: includeAssistant }),
    [internal, locale, t, includeAssistant],
  )
  const selectedFacets = useMemo(
    () => auditSelectedFacets(gridState.filters, t, locale, resolveLabel),
    [gridState.filters, locale, resolveLabel, t],
  )

  return (
    <div className="admin-ops-page table-page">
      <PageHeader
        actions={
          <Button
            disabled={pending || !!auditQuery.error || items.length === 0}
            onClick={() => exportEvents(items)}
          >
            <Download size={15} />
            {t('admin.exportCurrentPage', { count: items.length })}
          </Button>
        }
        eyebrow={adminBreadcrumb}
        title={t('admin.auditTitle')}
      />
      <DataGrid<AuditEvent>
        mode="remote"
        rows={items}
        rowId={(event) => event.id}
        columns={columns}
        state={gridState}
        onStateChange={applyGridState}
        ariaLabel={t('admin.auditTitle')}
        searchPlaceholder={t('admin.auditSearchPlaceholder')}
        emptyText={t('admin.noAuditEvents')}
        noMatchText={t('admin.noAuditEvents')}
        {...(auditQuery.error
          ? {
              errorText: t('admin.loadAuditEventsFailed'),
              onRetry: () => void auditQuery.refetch(),
            }
          : {})}
        pending={pending}
        total={total}
        serverFacets={serverFacets}
        facets={selectedFacets}
        pagination={navigation(items.length, auditQuery.data?.nextCursor)}
        toolbarExtras={
          <>
            <Select
              aria-label={t('common.workspace')}
              value={workspaceId}
              options={[
                { value: '', label: t('admin.auditWorkspaceAll') },
                ...workspaces.map(({ id, name }) => ({ value: id, label: name })),
              ]}
              onValueChange={updateWorkspace}
            />
            <Select
              aria-label={t('common.library')}
              value={libraryId}
              options={[
                { value: '', label: t('admin.auditLibraryAll') },
                ...visibleLibraries.map(({ id, name }) => ({ value: id, label: name })),
              ]}
              onValueChange={(id) => updateParam('libraryId', id)}
            />
            <div className="audit-details">
              <label className="check-field">
                <Checkbox
                  checked={internal}
                  onCheckedChange={(checked) => updateParam('internal', checked ? '1' : '')}
                />
                {t('admin.showInternal')}
              </label>
              <label className="check-field">
                <Checkbox
                  checked={includeAssistant}
                  onCheckedChange={(checked) => updateParam('assistant', checked ? '' : '0')}
                />
                {t('admin.auditIncludeAssistant')}
              </label>
            </div>
          </>
        }
      />
    </div>
  )
}
