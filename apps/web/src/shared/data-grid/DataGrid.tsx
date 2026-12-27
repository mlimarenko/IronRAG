import {
  DataTable,
  SearchBox,
  type DataTableColumn,
  type DataTableLabels,
  type TableColumnFilter,
  type TableSort,
} from '@/components/ui'
import { AlertTriangle, Check, Inbox, LoaderCircle, SearchX, type LucideIcon } from 'lucide-react'
import { useMemo, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { Tooltip } from '@/shared/Tooltip'
import { formatNumber } from '@/shared/format'
import { Button, NoticeState } from '@/shared/ui'
import { GridPagination } from './GridPagination'
import {
  gridColumnDisplayText,
  gridFacetValue,
  GRID_PAGE_SIZES,
  reduceGridState,
  resolveGridData,
  type GridAction,
  type ResolvedGridData,
} from './model'
import type {
  DataGridProps,
  GridColumn,
  GridFacetOption,
  GridFacetPage,
  GridFacets,
  GridNavigation,
  GridSelection,
  GridServerFacets,
} from './types'

/** A visually neutral column for the single-select control. */
const SELECT_COLUMN_ID = '__select'

type GridEmptyKind = 'empty' | 'noMatch'

type GridPhase = 'error' | 'pending' | 'ready'

/** What the controlled renderer resolves to: a remote page or the local pipeline. */
type GridResolved<Row> =
  | { kind: 'remote'; rows: Row[]; total: number | null; facets: GridFacets }
  | ({ kind: 'local' } & ResolvedGridData<Row>)

const GRID_EMPTY_ICONS: Record<GridEmptyKind, LucideIcon> = { empty: Inbox, noMatch: SearchX }

function gridPhase(errorText: string | undefined, pending: boolean): GridPhase {
  if (errorText !== undefined) return 'error'
  if (pending) return 'pending'
  return 'ready'
}

function cellContent<Row>(column: GridColumn<Row>, row: Row): ReactNode {
  if (column.cell) return column.cell(row)
  return gridColumnDisplayText(column, row)
}

/** A facet option the local pipeline or the server produced, keyed canonically. */
function filterOptions(
  options: readonly GridFacetOption[],
  selected: readonly string[],
  facetLabel: (key: string) => string | undefined,
): TableColumnFilter['options'] {
  const present = new Set(options.map((option) => option.key))
  const merged = [...options]
  for (const key of selected) {
    if (present.has(key)) continue
    // A value selected before the current page stopped carrying it stays in
    // the filter, so the operator can still see and clear the constraint.
    const value = gridFacetValue(key)
    merged.push({
      key,
      value,
      label: facetLabel(key) ?? (value === null ? '' : String(value)),
      count: -1,
    })
  }
  return merged.map((option) => {
    const label = option.value === null ? (facetLabel(option.key) ?? '') : option.label
    const raw = option.value === null ? label : String(option.value)
    return {
      value: option.key,
      label,
      ...(raw !== label ? { searchText: raw } : {}),
      // A count below zero means the server did not tell us; never invent one.
      ...(option.count >= 0 ? { count: option.count } : {}),
    }
  })
}

function singleSelection<Row>(
  selection: GridSelection<Row>,
): Extract<GridSelection<Row>, { activeRowId: string | null }> | null {
  return selection.mode === 'multiple' ? null : selection
}

function multipleSelection<Row>(
  selection: GridSelection<Row> | undefined,
): Extract<GridSelection<Row>, { mode: 'multiple' }> | null {
  return selection?.mode === 'multiple' ? selection : null
}

export function GridRowOpen({
  onOpen,
  children,
  label,
  hint,
  className = 'data-grid__row-open',
}: Readonly<{
  onOpen: () => void
  children: ReactNode
  label?: string
  hint?: string
  className?: string
}>) {
  const button = (
    <button
      type="button"
      data-slot="row-opener"
      className={className}
      aria-haspopup="dialog"
      aria-label={label}
      onFocus={({ currentTarget }) => {
        if (!currentTarget.matches(':active')) {
          currentTarget.scrollIntoView({ block: 'nearest', inline: 'nearest' })
        }
      }}
      onClick={(event) => {
        event.stopPropagation()
        onOpen()
      }}
    >
      {children}
    </button>
  )
  return hint ? <Tooltip content={hint}>{button}</Tooltip> : button
}

function GridSingleSelectCell<Row>({
  row,
  rowId,
  selection,
}: Readonly<{
  row: Row
  rowId: string
  selection: Extract<GridSelection<Row>, { activeRowId: string | null }>
}>) {
  const selectable = selection.isSelectable?.(row) ?? true
  const active = selection.activeRowId === rowId
  return (
    <button
      type="button"
      className="data-grid__select"
      aria-pressed={active}
      aria-disabled={!selectable}
      aria-label={selection.rowLabel(row)}
      onClick={(event) => {
        event.stopPropagation()
        if (selectable) selection.onActivate(row)
      }}
    >
      {active && <Check size={14} aria-hidden="true" />}
    </button>
  )
}

function GridEmptyNotice({ kind, text }: Readonly<{ kind: GridEmptyKind; text: string }>) {
  const Icon = GRID_EMPTY_ICONS[kind]
  return (
    <span className="data-grid__state-message">
      <Icon size={22} aria-hidden="true" />
      <strong>{text}</strong>
    </span>
  )
}

function GridLoadingNotice({ label }: Readonly<{ label: string }>) {
  return (
    <span className="data-grid__state-message">
      <LoaderCircle className="spin" size={20} aria-hidden="true" />
      <strong>{label}</strong>
    </span>
  )
}

function GridErrorNotice({
  description,
  retrying,
  retry,
}: Readonly<{ description: string; retrying: boolean; retry: (() => void) | undefined }>) {
  const { t } = useTranslation()
  return (
    <span className="data-grid__state-message data-grid__state-message--error">
      <AlertTriangle size={20} aria-hidden="true" />
      <strong>{description || t('common.error')}</strong>
      {retry && (
        <Button size="sm" onClick={retry} disabled={retrying} aria-busy={retrying}>
          {t('common.tryAgain')}
        </Button>
      )}
    </span>
  )
}

/** The one count under the toolbar: the rows in view, never a second total. */
export function GridCount({
  total,
  shown,
}: Readonly<{ total: number | null; shown: GridNavigation['shown'] }>) {
  const { t, i18n } = useTranslation()
  if (shown && (shown.from !== 1 || shown.to !== total)) {
    const from = formatNumber(shown.from, i18n.language)
    const range =
      shown.from === shown.to
        ? t('dataGrid.singleRow', { position: from })
        : t('dataGrid.rowRange', { from, to: formatNumber(shown.to, i18n.language) })
    return total === null
      ? range
      : t('dataGrid.paginationSummary', { range, total: formatNumber(total, i18n.language) })
  }
  return total === null
    ? null
    : t('dataGrid.resultsCount', {
        count: total,
        formattedCount: formatNumber(total, i18n.language),
      })
}

function buildRowActivation<Row>(
  onOpenRow: ((row: Row) => void) | undefined,
  selection: GridSelection<Row> | undefined,
) {
  if (onOpenRow) return { onActivate: onOpenRow }
  if (!selection) return undefined
  return {
    onActivate: selection.mode === 'multiple' ? selection.onToggle : selection.onActivate,
    ...(selection.isSelectable ? { canActivate: selection.isSelectable } : {}),
  }
}

function buildLocalPagination(
  resolved: {
    shown: { from: number; to: number } | null
    page: number
    pageCount: number
  },
  dispatch: (action: GridAction) => void,
) {
  return {
    shown: resolved.shown,
    canPrevious: resolved.page > 1,
    canNext: resolved.page < resolved.pageCount,
    onPrevious: () => dispatch({ type: 'page', page: resolved.page - 1 }),
    onNext: () => dispatch({ type: 'page', page: resolved.page + 1 }),
    // A local collection knows every page, so the whole set can be named.
    page: resolved.page,
    ...(resolved.pageCount > 1
      ? {
          pageTargets: Array.from({ length: resolved.pageCount }, (_, index) => index + 1),
          onPage: (next: number) => dispatch({ type: 'page', page: next }),
        }
      : {}),
  }
}

function buildServerColumnFilter({
  columnId,
  selected,
  serverFacets,
  serverPage,
  localOptions,
  onChange,
  t,
}: Readonly<{
  columnId: string
  selected: string[]
  serverFacets: GridServerFacets
  serverPage: GridFacetPage | undefined
  localOptions: GridFacetOption[]
  onChange: TableColumnFilter['onChange']
  t: (key: string) => string
}>): TableColumnFilter {
  const filter: TableColumnFilter = {
    selected,
    options: filterOptions(serverPage?.options ?? localOptions, selected, (key) => {
      const value = gridFacetValue(key)
      if (value === null) return t('dataGrid.nullValue')
      return localOptions.find((option) => option.key === key)?.label
    }),
    onChange,
    searchable: true,
    onSearch: (query) => serverFacets.onSearch(columnId, query),
    onOpenChange: (open) => {
      if (open) serverFacets.onOpen(columnId)
    },
  }
  if (serverPage?.hasMore) {
    filter.loadMore = {
      label: t('dataGrid.loadMoreValues'),
      onClick: () => serverFacets.onLoadMore(columnId),
      pending: serverPage.pending,
    }
  }
  if (!serverPage || serverPage.pending) {
    filter.state = { kind: 'loading', message: t('dataGrid.valuesLoading') }
  } else if (serverPage.error && serverPage.options.length === 0) {
    filter.state = { kind: 'error', message: t('dataGrid.valuesFailed') }
  }
  return filter
}

function buildDataGridLabels(
  ariaLabel: string,
  multipleHeaderLabel: string | undefined,
  rowLabels: Map<string, string>,
  t: ReturnType<typeof useTranslation>['t'],
): DataTableLabels {
  return {
    sort: (column, next) =>
      next === 'ascending'
        ? `${column}: ${t('dataGrid.sortAscending')}`
        : next === 'descending'
          ? `${column}: ${t('dataGrid.sortDescending')}`
          : `${column}: ${t('dataGrid.clearSort')}`,
    filter: (column, count) =>
      count > 0
        ? `${t('dataGrid.filterValues', { column })} (${count})`
        : t('dataGrid.filterValues', { column }),
    clear: (column) => `${t('dataGrid.clearColumn')}: ${column}`,
    search: t('dataGrid.filterSearch'),
    noOptions: t('dataGrid.noValues'),
    columns: t('dataGrid.columns'),
    clearAll: t('dataGrid.clearFilters'),
    selectPage: multipleHeaderLabel ?? ariaLabel,
    selectRow: (key) => rowLabels.get(key) ?? key,
    showColumn: (column) => t('dataGrid.showColumn', { column }),
    columnWidth: (column) => t('dataGrid.columnWidth', { column }),
    pinColumn: (column) => t('dataGrid.pinColumn', { column }),
    pinUnavailable: t('dataGrid.pinUnavailable'),
    unpinColumn: (column) => t('dataGrid.unpinColumn', { column }),
    moveColumnEarlier: (column) => t('dataGrid.moveColumnEarlier', { column }),
    moveColumnLater: (column) => t('dataGrid.moveColumnLater', { column }),
    resetColumns: t('dataGrid.resetColumns'),
  }
}

function buildDataGridTableState(
  phase: 'ready' | 'pending' | 'error',
  errorText: string | undefined,
  pending: boolean,
  onRetry: (() => void) | undefined,
  loadingLabel: string,
) {
  if (phase === 'error') {
    return {
      kind: 'error' as const,
      content: <GridErrorNotice description={errorText ?? ''} retrying={pending} retry={onRetry} />,
    }
  }
  if (phase === 'pending') {
    return { kind: 'loading' as const, content: <GridLoadingNotice label={loadingLabel} /> }
  }
  return undefined
}

function applySelectionChange<Row>(
  next: ReadonlySet<string>,
  multiple: ReturnType<typeof multipleSelection<Row>>,
  tableRows: Row[],
  rowId: (row: Row) => string,
) {
  if (!multiple) return
  const selectable = tableRows.filter((row) => multiple.isSelectable?.(row) ?? true)
  if (selectable.length === 0) return
  const keys = selectable.map((row) => rowId(row))
  const allSelected = keys.length > 0 && keys.every((key) => next.has(key))
  const noneSelected = keys.every((key) => !next.has(key))
  if (allSelected || noneSelected) {
    multiple.onToggleAll(allSelected, selectable)
    return
  }
  for (const row of selectable) {
    if (next.has(rowId(row)) !== multiple.selectedIds.has(rowId(row))) multiple.onToggle(row)
  }
}

function buildSelectionProp<Row>(
  multiple: ReturnType<typeof multipleSelection<Row>>,
  tableRows: Row[],
  rowId: (row: Row) => string,
) {
  if (multiple === null) return {}
  return {
    selection: {
      selected: multiple.selectedIds,
      onChange: (next: ReadonlySet<string>) =>
        applySelectionChange(next, multiple, tableRows, rowId),
      ...(multiple.isSelectable === undefined
        ? {}
        : { canSelect: (row: Row) => multiple.isSelectable?.(row) ?? true }),
    },
  }
}

function buildColumnFilter<Row>({
  column,
  filters,
  facetsByColumn,
  serverFacets,
  changeFilter,
  t,
}: Readonly<{
  column: GridColumn<Row>
  filters: Record<string, string[]>
  facetsByColumn: Record<string, GridFacetOption[]>
  serverFacets: GridServerFacets | undefined
  changeFilter: (columnId: string) => TableColumnFilter['onChange']
  t: (key: string) => string
}>): TableColumnFilter {
  const selected = filters[column.id] ?? []
  const localOptions = facetsByColumn[column.id] ?? []
  if (serverFacets) {
    return buildServerColumnFilter({
      columnId: column.id,
      selected,
      serverFacets,
      serverPage: serverFacets.page(column.id),
      localOptions,
      onChange: changeFilter(column.id),
      t,
    })
  }
  return {
    selected,
    options: filterOptions(localOptions, selected, (key) => {
      const value = gridFacetValue(key)
      return value === null ? t('dataGrid.nullValue') : undefined
    }),
    onChange: changeFilter(column.id),
    searchable: true,
  }
}

function buildDataGridColumns<Row>({
  columns,
  service,
  single,
  rowId,
  filterFor,
}: Readonly<{
  columns: readonly GridColumn<Row>[]
  service: NonNullable<DataGridProps<Row>['serviceColumns']>
  single: ReturnType<typeof singleSelection<Row>>
  rowId: (row: Row) => string
  filterFor: (column: GridColumn<Row>) => TableColumnFilter
}>): DataTableColumn<Row>[] {
  const tableColumns: DataTableColumn<Row>[] = [
    ...columns.map((column): DataTableColumn<Row> => ({
      id: column.id,
      header: column.label,
      ...(column.align === undefined ? {} : { align: column.align }),
      ...(column.width === undefined ? {} : { width: column.width }),
      sortable: true,
      cell: (row) => cellContent(column, row),
      filter: filterFor(column),
    })),
    ...service.map((column): DataTableColumn<Row> => ({
      id: column.id,
      header: column.label,
      ...(column.align === undefined ? {} : { align: column.align }),
      ...(column.width === undefined ? {} : { width: column.width }),
      required: true,
      cell: (row) => <span className="data-grid__service-cell">{column.cell(row)}</span>,
    })),
  ]
  if (single) {
    tableColumns.unshift({
      id: SELECT_COLUMN_ID,
      header: single.headerLabel,
      align: 'start',
      cell: (row) => <GridSingleSelectCell row={row} rowId={rowId(row)} selection={single} />,
    })
  }
  return tableColumns
}

function buildTableSort(sort: DataGridProps<unknown>['state']['sort']): TableSort | undefined {
  if (!sort) return undefined
  return {
    column: sort.columnId,
    direction: sort.direction === 'asc' ? 'ascending' : 'descending',
  }
}

function applyTableSortChange(
  next: TableSort | undefined,
  currentSort: DataGridProps<unknown>['state']['sort'],
  dispatch: (action: GridAction) => void,
) {
  if (!next) {
    if (currentSort) dispatch({ type: 'clearSort', columnId: currentSort.columnId })
    return
  }
  dispatch({
    type: 'sort',
    columnId: next.column,
    direction: next.direction === 'ascending' ? 'asc' : 'desc',
  })
}

function buildColumnPreferencesProp(
  columnPreferences: DataGridProps<unknown>['columnPreferences'],
  onColumnPreferencesChange: DataGridProps<unknown>['onColumnPreferencesChange'],
) {
  if (columnPreferences === undefined || onColumnPreferencesChange === undefined) return {}
  return { columnPreferences, onColumnPreferencesChange }
}

export function DataGrid<Row>(props: DataGridProps<Row>) {
  const { t } = useTranslation()
  const {
    rows,
    rowId,
    columns,
    serviceColumns,
    columnPreferences,
    onColumnPreferencesChange,
    selection,
    onOpenRow,
    state,
    onStateChange,
    ariaLabel,
    searchPlaceholder,
    searchRef,
    emptyText,
    emptyDescription,
    noMatchText,
    errorText,
    onRetry,
    pending = false,
    pageSizeOptions = GRID_PAGE_SIZES,
    className,
    toolbarExtras,
  } = props
  const remote = props.mode === 'remote' ? props : undefined

  const resolved = useMemo<GridResolved<Row>>(
    () =>
      remote
        ? {
            kind: 'remote' as const,
            rows: remote.rows,
            total: remote.total,
            facets: remote.facets ?? {},
          }
        : { kind: 'local' as const, ...resolveGridData(rows, columns, state, rowId) },
    [remote, rows, columns, state, rowId],
  )

  const dispatch = (action: GridAction) => {
    onStateChange((current) => reduceGridState(current, action))
  }

  const { rows: pageRows, total } = resolved
  const pagination =
    resolved.kind === 'local' ? buildLocalPagination(resolved, dispatch) : remote?.pagination
  // The page in view, not the rows array, decides when the reader starts over.
  // A cursor chain without proven page numbers still names the first row it shows.
  const pageKey = pagination
    ? `${pagination.page ?? pagination.shown?.from ?? ''}:${state.pageSize}`
    : undefined
  const filteredColumns = Object.values(state.filters).filter((values) => values.length > 0).length
  const hasQuery = state.search.trim() !== '' || filteredColumns > 0
  const canPage = Boolean(pagination?.canPrevious || pagination?.canNext)
  const trulyEmpty = total === 0 && pageRows.length === 0 && !hasQuery && !canPage
  const service = useMemo(() => serviceColumns ?? [], [serviceColumns])
  const facetsByColumn = resolved.facets
  const serverFacets: GridServerFacets | undefined = remote?.serverFacets

  const phase = gridPhase(errorText, pending)
  const tableRows = useMemo(() => (phase === 'ready' ? pageRows : []), [phase, pageRows])

  const single = selection ? singleSelection(selection) : null
  const multiple = multipleSelection(selection)
  const rowActivation = buildRowActivation(onOpenRow, selection)

  const rowLabels = useMemo(() => {
    if (!multiple) return new Map<string, string>()
    return new Map(tableRows.map((row) => [rowId(row), multiple.rowLabel(row)]))
  }, [multiple, rowId, tableRows])

  const tableSort = buildTableSort(state.sort)
  const setSort = (next: TableSort | undefined) => applyTableSortChange(next, state.sort, dispatch)

  const changeFilter =
    (columnId: string): TableColumnFilter['onChange'] =>
    (_, change) => {
      dispatch(
        change.type === 'clear'
          ? { type: 'clearColumnFilter', columnId }
          : { type: 'toggleFilter', columnId, key: change.value },
      )
    }

  const filterFor = (column: GridColumn<Row>) =>
    buildColumnFilter({
      column,
      filters: state.filters,
      facetsByColumn,
      serverFacets,
      changeFilter,
      t,
    })

  const tableColumns = buildDataGridColumns({ columns, service, single, rowId, filterFor })

  const labels = buildDataGridLabels(ariaLabel, multiple?.headerLabel, rowLabels, t)

  if (phase === 'ready' && trulyEmpty && toolbarExtras == null) {
    return (
      <div role="status">
        <NoticeState
          title={emptyText}
          description={emptyDescription}
          icon={<Inbox size={26} aria-hidden="true" />}
        />
      </div>
    )
  }

  const tableState = buildDataGridTableState(
    phase,
    errorText,
    pending,
    onRetry,
    t('common.loading'),
  )

  return (
    <div className={`data-grid ${className ?? ''}`} aria-busy={pending || undefined}>
      <DataTable<Row>
        label={ariaLabel}
        labels={labels}
        rows={tableRows}
        rowKey={rowId}
        columns={tableColumns}
        {...(pageKey === undefined ? {} : { pageKey })}
        {...(tableSort === undefined ? {} : { sort: tableSort })}
        onSortChange={setSort}
        {...buildColumnPreferencesProp(columnPreferences, onColumnPreferencesChange)}
        {...(filteredColumns > 1 ? { onClearAll: () => dispatch({ type: 'clearFilters' }) } : {})}
        {...(rowActivation ? { rowActivation } : {})}
        {...buildSelectionProp(multiple, tableRows, rowId)}
        {...(tableState === undefined ? {} : { state: tableState })}
        empty={
          <GridEmptyNotice
            kind={trulyEmpty ? 'empty' : 'noMatch'}
            text={trulyEmpty ? emptyText : noMatchText}
          />
        }
        toolbar={
          <>
            <SearchBox
              ref={searchRef}
              value={state.search}
              placeholder={searchPlaceholder}
              onChange={(value) => dispatch({ type: 'search', value })}
            />
            {toolbarExtras}
            <span className="data-grid__count" aria-live="polite">
              {phase === 'ready' && <GridCount total={total} shown={pagination?.shown ?? null} />}
            </span>
          </>
        }
      />
      {phase !== 'error' && pagination && (
        <GridPagination
          {...pagination}
          label={ariaLabel}
          total={total}
          pageSize={state.pageSize}
          onPageSize={(pageSize) => dispatch({ type: 'pageSize', pageSize })}
          pageSizeOptions={pageSizeOptions}
          pending={phase === 'pending'}
        />
      )}
    </div>
  )
}
