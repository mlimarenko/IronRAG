import { ArrowLeft, ArrowRight, Pin } from 'lucide-react'
import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type MouseEvent,
  type ReactNode,
  type Ref,
} from 'react'
import { Button } from './button'
import { classes } from './classes'
import { ColumnFilter, type TableColumnFilter, type TableFilterLabels } from './data-table-filter'
import { Checkbox } from './checkbox'
import { Input } from './input'
import { Popover, PopoverContent, PopoverTrigger } from './popover'
import { updateScrollEdges } from './scroll-edges'
import {
  clampTableColumnWidth,
  TABLE_COLUMN_MAX_WIDTH,
  TABLE_COLUMN_MIN_WIDTH,
  orderTableColumns,
  pinnedColumnOffsets,
  tableColumnWidth,
  type TableColumnPreferences,
} from './table-columns'
import {
  Table,
  TableBody,
  TableCaption,
  TableCell,
  TableHead,
  TableHeader,
  TableRegion,
  TableRow,
} from './table'

type TableSortDirection = 'ascending' | 'descending'
export interface TableSort {
  column: string
  direction: TableSortDirection
}

export interface DataTableColumn<Row> {
  id: string
  header: string
  cell: (row: Row) => ReactNode
  sortable?: boolean
  filter?: TableColumnFilter
  required?: boolean
  align?: 'start' | 'end'
  width?: number
}

export interface DataTableLabels extends TableFilterLabels {
  sort: (column: string, next: TableSortDirection | undefined) => string
  columns: string
  clearAll: string
  selectPage: string
  selectRow: (key: string) => string
  showColumn: (column: string) => string
  columnWidth: (column: string) => string
  pinColumn: (column: string) => string
  pinUnavailable: string
  unpinColumn: (column: string) => string
  moveColumnEarlier: (column: string) => string
  moveColumnLater: (column: string) => string
  resetColumns: string
}

interface DataTableSelection<Row> {
  selected: ReadonlySet<string>
  onChange: (keys: Set<string>) => void
  canSelect?: (row: Row) => boolean
  actions?: ReactNode
}

interface DataTableRowActivation<Row> {
  onActivate: (row: Row) => void
  canActivate?: (row: Row) => boolean
}

export interface DataTableProps<Row> {
  columns: readonly DataTableColumn<Row>[]
  rows: readonly Row[]
  rowKey: (row: Row) => string
  label: string
  labels: DataTableLabels
  sort?: TableSort
  onSortChange?: (sort: TableSort | undefined) => void
  onClearAll?: () => void
  columnPreferences?: TableColumnPreferences
  onColumnPreferencesChange?: (next: TableColumnPreferences) => void
  selection?: DataTableSelection<Row>
  rowActivation?: DataTableRowActivation<Row>
  state?: { kind: 'loading' | 'error'; content: ReactNode }
  empty: ReactNode
  toolbar?: ReactNode
  density?: 'comfortable' | 'compact'
  className?: string
  /**
   * The page the rows belong to. A different key starts the region at its
   * first row; a new `rows` array for the same key keeps the reader's place,
   * so refreshes and snapshots do not jump. Horizontal scroll is never reset.
   */
  pageKey?: string
}

const interactiveControls = [
  'a',
  'button',
  'input',
  'select',
  'textarea',
  'summary',
  'label',
  "[contenteditable]:not([contenteditable='false'])",
  "[role='button']",
  "[role='link']",
  "[role='checkbox']",
  "[role='radio']",
  "[role='switch']",
  "[role='menuitem']",
  "[role='menuitemcheckbox']",
  "[role='menuitemradio']",
  "[role='option']",
  "[role='tab']",
  "[role='textbox']",
  "[role='combobox']",
  "[role='slider']",
  "[role='spinbutton']",
].join(',')

function SortControl({
  column,
  direction,
  onChange,
  label,
}: {
  column: string
  direction?: TableSortDirection | undefined
  onChange: (next: TableSortDirection | undefined) => void
  label: DataTableLabels['sort']
}) {
  const next =
    direction === 'ascending' ? 'descending' : direction === 'descending' ? undefined : 'ascending'
  return (
    <Button
      type="button"
      variant="ghost"
      size="sm"
      className="pui-data-table__sort"
      aria-label={label(column, next)}
      onClick={() => onChange(next)}
    >
      <span>{column}</span>
      <span className="pui-data-table__sort-mark" aria-hidden="true">
        {direction === 'ascending' ? '↑' : direction === 'descending' ? '↓' : '↕'}
      </span>
    </Button>
  )
}

function PageCheckbox({
  checked,
  mixed,
  disabled,
  label,
  onChange,
}: {
  checked: boolean
  mixed: boolean
  disabled: boolean
  label: string
  onChange: (checked: boolean) => void
}) {
  return (
    <label className="pui-data-table__check-target">
      <Checkbox
        aria-label={label}
        checked={mixed ? 'indeterminate' : checked}
        disabled={disabled}
        onCheckedChange={(value) => onChange(value === true)}
      />
    </label>
  )
}

function revealTableFocus(viewport: HTMLDivElement, table: HTMLTableElement) {
  const active = viewport.ownerDocument.activeElement
  if (
    !active?.matches(':focus-visible') ||
    !table.contains(active) ||
    viewport.matches(':active')
  ) {
    return
  }
  const target = active.closest('.pui-data-table__check-target') ?? active
  target.scrollIntoView?.({ inline: 'nearest', block: 'nearest', behavior: 'instant' })
}

function ColumnWidthInput({
  label,
  value,
  onChange,
}: {
  label: string
  value: number
  onChange: (next: number) => void
}) {
  const [draft, setDraft] = useState<string | null>(null)
  return (
    <Input
      className="pui-table-column__width-input"
      type="number"
      inputMode="numeric"
      min={TABLE_COLUMN_MIN_WIDTH}
      max={TABLE_COLUMN_MAX_WIDTH}
      step={1}
      aria-label={label}
      value={draft ?? value}
      onChange={(event) => {
        const raw = event.target.value
        setDraft(raw)
        const parsed = Number.parseInt(raw, 10)
        if (!Number.isFinite(parsed)) return
        const next = clampTableColumnWidth(parsed)
        if (next === parsed && next !== value) onChange(next)
      }}
      onBlur={(event) => {
        const parsed = event.target.valueAsNumber
        const next = Number.isFinite(parsed) ? clampTableColumnWidth(parsed) : value
        setDraft(null)
        if (next !== value) onChange(next)
      }}
    />
  )
}

function ColumnSettings<Row>({
  columns,
  visible,
  locked,
  forced,
  pinned,
  pinnedOffsets,
  widthOf,
  labels,
  onToggleHidden,
  onTogglePinned,
  onMove,
  onChangeWidth,
  onReset,
}: {
  columns: readonly DataTableColumn<Row>[]
  visible: ReadonlySet<string>
  locked: ReadonlySet<string>
  forced: ReadonlySet<string>
  pinned: ReadonlySet<string>
  pinnedOffsets: ReadonlyMap<string, number>
  widthOf: (column: DataTableColumn<Row>) => number
  labels: DataTableLabels
  onToggleHidden: (id: string, hidden: boolean) => void
  onTogglePinned: (id: string) => void
  onMove: (id: string, delta: -1 | 1) => void
  onChangeWidth: (id: string, width: number) => void
  onReset: () => void
}) {
  const moved = useRef<HTMLElement | null>(null)
  useLayoutEffect(() => {
    moved.current?.focus()
    moved.current = null
  })
  return (
    <div className="pui-table-columns">
      <div className="pui-table-columns__header">
        <strong>{labels.columns}</strong>
        <Button type="button" size="xs" variant="ghost" onClick={onReset}>
          {labels.resetColumns}
        </Button>
      </div>
      <fieldset className="pui-table-columns__list" aria-label={labels.columns}>
        {columns.map((column, index) => {
          const pinnedColumn = pinned.has(column.id)
          const canMove = (delta: number) => {
            const neighbor = columns[index + delta]
            return neighbor && pinnedOffsets.has(column.id) === pinnedOffsets.has(neighbor.id)
          }
          const isHidden = !visible.has(column.id)
          const width = widthOf(column)
          return (
            <div
              className="pui-table-column"
              key={column.id}
              data-hidden={isHidden || undefined}
              data-pinned={pinnedColumn || undefined}
            >
              <label className="pui-table-popover__option pui-table-column__visibility">
                <Checkbox
                  aria-label={labels.showColumn(column.header)}
                  checked={!isHidden}
                  disabled={locked.has(column.id) || forced.has(column.id)}
                  onCheckedChange={(checked) => onToggleHidden(column.id, checked !== true)}
                />
                <span>{column.header}</span>
              </label>
              <div className="pui-table-column__controls">
                <ColumnWidthInput
                  label={labels.columnWidth(column.header)}
                  value={width}
                  onChange={(next) => onChangeWidth(column.id, next)}
                />
                <Button
                  type="button"
                  size="icon-xs"
                  variant={pinnedColumn ? 'secondary' : 'ghost'}
                  aria-label={
                    pinnedColumn
                      ? labels.unpinColumn(column.header)
                      : labels.pinColumn(column.header)
                  }
                  aria-pressed={pinnedColumn}
                  onClick={() => onTogglePinned(column.id)}
                >
                  <Pin size={14} aria-hidden="true" />
                </Button>
                <Button
                  type="button"
                  size="icon-xs"
                  variant="ghost"
                  aria-label={labels.moveColumnEarlier(column.header)}
                  disabled={!canMove(-1)}
                  onClick={(event) => {
                    moved.current = !canMove(-2)
                      ? (event.currentTarget.nextElementSibling as HTMLElement)
                      : event.currentTarget
                    onMove(column.id, -1)
                  }}
                >
                  <ArrowLeft size={14} aria-hidden="true" />
                </Button>
                <Button
                  type="button"
                  size="icon-xs"
                  variant="ghost"
                  aria-label={labels.moveColumnLater(column.header)}
                  disabled={!canMove(1)}
                  onClick={(event) => {
                    moved.current = !canMove(2)
                      ? (event.currentTarget.previousElementSibling as HTMLElement)
                      : event.currentTarget
                    onMove(column.id, 1)
                  }}
                >
                  <ArrowRight size={14} aria-hidden="true" />
                </Button>
              </div>
              {pinnedColumn && !isHidden && !pinnedOffsets.has(column.id) && (
                <small role="status" className="col-span-full">
                  {labels.pinUnavailable}
                </small>
              )}
            </div>
          )
        })}
      </fieldset>
    </div>
  )
}

const SELECTION_COLUMN_WIDTH = 48

export function DataTable<Row>({
  columns,
  rows,
  rowKey,
  label,
  labels,
  sort,
  onSortChange,
  onClearAll,
  columnPreferences,
  onColumnPreferencesChange,
  selection,
  rowActivation,
  state,
  empty,
  toolbar,
  density = 'comfortable',
  className,
  pageKey,
}: DataTableProps<Row>) {
  const region = useRef<HTMLDivElement>(null)
  const table = useRef<HTMLTableElement>(null)
  const headerControls = useRef(new Map<string, HTMLButtonElement>())
  const previousPageKey = useRef(pageKey)
  const [regionWidth, setRegionWidth] = useState(0)
  const [textScale, setTextScale] = useState(1)
  const hiddenIds = new Set(columnPreferences?.hidden ?? [])
  const pinnedIds = new Set(columnPreferences?.pinned ?? [])
  const orderedColumns = orderTableColumns(columns, columnPreferences?.order ?? [])
  const firstColumnId = columns[0]?.id
  const lockedIds = new Set(
    orderedColumns
      .filter((column) => column.required || column.id === firstColumnId)
      .map((column) => column.id),
  )
  const forcedIds = new Set(
    orderedColumns
      .filter(
        (column) =>
          lockedIds.has(column.id) ||
          sort?.column === column.id ||
          Boolean(column.filter?.selected.length),
      )
      .map((column) => column.id),
  )
  const shown = orderedColumns.filter(
    (column) => forcedIds.has(column.id) || !hiddenIds.has(column.id),
  )
  const visibleIds = new Set(shown.map((column) => column.id))
  const widthOf = (column: DataTableColumn<Row>) =>
    tableColumnWidth(column.width, columnPreferences?.widths[column.id])
  const renderedWidth = (column: DataTableColumn<Row>) => Math.round(widthOf(column) * textScale)
  const selectionWidth = selection ? Math.round(SELECTION_COLUMN_WIDTH * textScale) : 0
  const pinnedOffsets = pinnedColumnOffsets(shown, pinnedIds, renderedWidth, regionWidth)
  const grouped = [...orderedColumns].sort(
    (a, b) => Number(pinnedOffsets.has(b.id)) - Number(pinnedOffsets.has(a.id)),
  )
  const visible = grouped.filter((column) => visibleIds.has(column.id))
  const pinnedWidth = visible.reduce(
    (sum, column) => sum + (pinnedOffsets.has(column.id) ? renderedWidth(column) : 0),
    0,
  )
  const totalWidth = visible.reduce((sum, column) => sum + renderedWidth(column), selectionWidth)
  // Leave one data column elastic without moving pins or overriding saved widths.
  const fillColumn =
    regionWidth > totalWidth &&
    columns.find(
      ({ id, required }) =>
        visibleIds.has(id) &&
        !required &&
        !pinnedOffsets.has(id) &&
        columnPreferences?.widths[id] === undefined,
    )
  const active = orderedColumns.filter((column) => column.filter?.selected.length)
  const hasColumnControl = Boolean(
    columnPreferences && onColumnPreferencesChange && columns.length > 1,
  )
  const selectableKeys = selection
    ? rows.filter((row) => selection.canSelect?.(row) !== false).map(rowKey)
    : []
  const selectedOnPage = selectableKeys.filter((key) => selection?.selected.has(key)).length
  const stateContent = state?.content ?? empty

  useLayoutEffect(() => {
    if (previousPageKey.current !== pageKey) {
      previousPageKey.current = pageKey
      if (region.current) region.current.scrollTop = 0
    } else if (region.current && table.current) {
      // Bulk actions can move a fixed-height table without triggering ResizeObserver.
      revealTableFocus(region.current, table.current)
    }
  }, [pageKey, selection?.selected.size, pinnedWidth])

  useEffect(() => {
    const viewport = region.current
    const grid = table.current
    const header = grid?.tHead
    if (!viewport || !grid || !header) return

    const updateEdges = () => updateScrollEdges(viewport)
    const resize = new ResizeObserver(() => {
      const width = viewport.clientWidth
      setRegionWidth((current) => (current === width ? current : width))
      // Column settings use the default 16px rem. Text zoom must scale pins and cells together.
      setTextScale(Number.parseFloat(getComputedStyle(document.documentElement).fontSize) / 16 || 1)
      viewport.style.scrollPaddingBlockStart = `${header.offsetHeight + 4}px`
      revealTableFocus(viewport, grid)
      updateEdges()
    })
    resize.observe(viewport)
    resize.observe(grid)
    resize.observe(header)
    viewport.addEventListener('scroll', updateEdges, { passive: true })
    return () => {
      resize.disconnect()
      viewport.removeEventListener('scroll', updateEdges)
    }
  }, [])

  function headerControl(id: string): Ref<HTMLButtonElement> {
    return (node) => {
      if (node) headerControls.current.set(id, node)
      else headerControls.current.delete(id)
    }
  }

  function restoreHeaderFocus(id?: string) {
    const staysVisible = id && (!hiddenIds.has(id) || lockedIds.has(id) || sort?.column === id)
    const trigger = staysVisible ? headerControls.current.get(id) : undefined
    ;(trigger ?? region.current)?.focus()
  }

  function updateColumnPreferences(next: Partial<TableColumnPreferences>) {
    if (!columnPreferences || !onColumnPreferencesChange) return
    onColumnPreferencesChange({
      hidden: next.hidden ? [...next.hidden] : [...hiddenIds],
      order: next.order ? [...next.order] : orderedColumns.map((column) => column.id),
      widths: next.widths ? { ...next.widths } : { ...columnPreferences.widths },
      pinned: next.pinned ? [...next.pinned] : [...pinnedIds],
    })
  }

  function toggleColumnHidden(id: string, hidden: boolean) {
    const next = new Set(hiddenIds)
    if (hidden) next.add(id)
    else next.delete(id)
    updateColumnPreferences({ hidden: [...next] })
  }

  function toggleColumnPinned(id: string) {
    const next = new Set(pinnedIds)
    if (next.has(id)) next.delete(id)
    else next.add(id)
    updateColumnPreferences({ pinned: [...next] })
  }

  function moveColumn(id: string, delta: -1 | 1) {
    const index = grouped.findIndex((column) => column.id === id)
    const neighbor = grouped[index + delta]
    if (index < 0 || !neighbor) return
    // The pinned group depends on viewport width. Persist only the requested swap.
    const order = orderedColumns.map((column) => {
      if (column.id === id) return neighbor.id
      return column.id === neighbor.id ? id : column.id
    })
    updateColumnPreferences({ order })
  }

  function changeColumnWidth(id: string, width: number) {
    if (!columnPreferences) return
    updateColumnPreferences({ widths: { ...columnPreferences.widths, [id]: width } })
  }

  function resetColumnPreferences() {
    updateColumnPreferences({
      hidden: [],
      order: columns.map((column) => column.id),
      widths: {},
      pinned: [],
    })
  }

  function setSelection(keys: readonly string[], selected: boolean) {
    if (!selection) return
    const next = new Set(selection.selected)
    for (const key of keys) {
      if (selected) next.add(key)
      else next.delete(key)
    }
    selection.onChange(next)
  }

  function activateRow(event: MouseEvent<HTMLTableRowElement>, row: Row) {
    if (!rowActivation) return
    const target = event.target
    if (!(target instanceof Node) || !event.currentTarget.contains(target)) return
    if (event.defaultPrevented) return
    if (target instanceof Element && target.closest(interactiveControls)) return
    event.currentTarget
      .querySelector<HTMLButtonElement>('[data-slot="row-opener"]')
      ?.focus({ preventScroll: true })
    rowActivation.onActivate(row)
  }

  return (
    <div className={classes('pui-data-table', className)} data-density={density}>
      {(toolbar || active.length > 0 || hasColumnControl || selection?.actions) && (
        <div className="pui-data-table__toolbar">
          {toolbar}
          {active.map((column) => (
            <Button
              key={column.id}
              type="button"
              size="sm"
              variant="secondary"
              aria-label={labels.clear(column.header)}
              onClick={() => {
                restoreHeaderFocus(column.id)
                column.filter?.onChange([], { type: 'clear' })
              }}
            >
              {column.header} <span aria-hidden="true">{column.filter?.selected.length} ×</span>
            </Button>
          ))}
          {active.length > 0 && onClearAll && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() => {
                restoreHeaderFocus(active[0]?.id)
                onClearAll()
              }}
            >
              {labels.clearAll}
            </Button>
          )}
          {hasColumnControl && (
            <Popover>
              <PopoverTrigger asChild>
                <Button type="button" variant="outline" size="sm">
                  {labels.columns}
                </Button>
              </PopoverTrigger>
              <PopoverContent
                className="pui-table-popover w-[min(24rem,calc(100vw-1rem))]"
                aria-label={labels.columns}
                align="end"
              >
                <ColumnSettings
                  columns={grouped}
                  visible={visibleIds}
                  locked={lockedIds}
                  forced={forcedIds}
                  pinned={pinnedIds}
                  pinnedOffsets={pinnedOffsets}
                  widthOf={widthOf}
                  labels={labels}
                  onToggleHidden={toggleColumnHidden}
                  onTogglePinned={toggleColumnPinned}
                  onMove={moveColumn}
                  onChangeWidth={changeColumnWidth}
                  onReset={resetColumnPreferences}
                />
              </PopoverContent>
            </Popover>
          )}
          {selection?.actions}
        </div>
      )}
      <TableRegion
        ref={region}
        aria-label={label}
        className="pui-data-table__region"
        style={{ scrollPaddingInlineStart: pinnedWidth + 4 }}
        onFocusCapture={(event) => {
          if (pinnedWidth && !event.target.closest('[data-pinned]') && table.current) {
            revealTableFocus(event.currentTarget, table.current)
          }
        }}
        aria-busy={state?.kind === 'loading'}
      >
        <Table
          ref={table}
          className="pui-data-table__table"
          style={
            hasColumnControl
              ? { width: fillColumn ? '100%' : totalWidth, tableLayout: 'fixed' }
              : undefined
          }
        >
          <TableCaption className="pui-data-table__caption">{label}</TableCaption>
          {hasColumnControl && (
            <colgroup>
              {selection && <col style={{ width: selectionWidth }} />}
              {visible.map((column) => (
                <col
                  key={column.id}
                  style={column === fillColumn ? undefined : { width: renderedWidth(column) }}
                />
              ))}
            </colgroup>
          )}
          <TableHeader>
            <TableRow>
              {selection && (
                <TableHead scope="col" className="pui-data-table__selection pointer-coarse:px-0.5">
                  <PageCheckbox
                    checked={selectableKeys.length > 0 && selectedOnPage === selectableKeys.length}
                    mixed={selectedOnPage > 0 && selectedOnPage < selectableKeys.length}
                    disabled={!selectableKeys.length}
                    label={labels.selectPage}
                    onChange={(checked) => setSelection(selectableKeys, checked)}
                  />
                </TableHead>
              )}
              {visible.map((column) => {
                const direction = sort?.column === column.id ? sort.direction : undefined
                const pinnedOffset = pinnedOffsets.get(column.id)
                const pinned = pinnedOffset !== undefined
                return (
                  <TableHead
                    key={column.id}
                    scope="col"
                    className={hasColumnControl ? 'pointer-coarse:px-0.5' : undefined}
                    data-align={column.align}
                    data-pinned={pinned || undefined}
                    style={
                      pinned
                        ? ({ '--pui-pin-offset': `${pinnedOffset}px` } as CSSProperties)
                        : undefined
                    }
                    aria-sort={direction}
                  >
                    <div className="pui-data-table__heading">
                      {column.sortable && onSortChange ? (
                        <SortControl
                          column={column.header}
                          direction={direction}
                          label={labels.sort}
                          onChange={(next) =>
                            onSortChange(next ? { column: column.id, direction: next } : undefined)
                          }
                        />
                      ) : (
                        <span>{column.header}</span>
                      )}
                      {column.filter && (
                        <ColumnFilter
                          column={column.header}
                          filter={{
                            ...column.filter,
                            onChange: (values, action) => {
                              if (!values.length && hiddenIds.has(column.id)) {
                                restoreHeaderFocus(column.id)
                              }
                              column.filter!.onChange(values, action)
                            },
                          }}
                          labels={labels}
                          triggerRef={headerControl(column.id)}
                        />
                      )}
                    </div>
                  </TableHead>
                )
              })}
            </TableRow>
          </TableHeader>
          <TableBody>
            {(state || !rows.length) && (
              <TableRow>
                <TableCell
                  colSpan={Math.max(1, visible.length + Number(Boolean(selection)))}
                  className="pui-data-table__status"
                >
                  <div role={state?.kind === 'error' ? 'alert' : 'status'}>{stateContent}</div>
                </TableCell>
              </TableRow>
            )}
            {rows.map((row) => {
              const key = rowKey(row)
              const selected = selection?.selected.has(key) ?? false
              const activation =
                rowActivation?.canActivate?.(row) === false ? undefined : rowActivation
              return (
                <TableRow
                  key={key}
                  data-row-key={key}
                  data-selected={selected || undefined}
                  data-activatable={activation ? true : undefined}
                  onClick={activation ? (event) => activateRow(event, row) : undefined}
                >
                  {selection && (
                    <TableCell className="pui-data-table__selection pointer-coarse:px-0.5">
                      <label className="pui-data-table__check-target">
                        <Checkbox
                          aria-label={labels.selectRow(key)}
                          disabled={selection.canSelect?.(row) === false}
                          checked={selected}
                          onCheckedChange={(checked) => setSelection([key], checked === true)}
                        />
                      </label>
                    </TableCell>
                  )}
                  {visible.map((column) => {
                    const pinnedOffset = pinnedOffsets.get(column.id)
                    const pinned = pinnedOffset !== undefined
                    return (
                      <TableCell
                        key={column.id}
                        data-align={column.align}
                        data-pinned={pinned || undefined}
                        style={
                          pinned
                            ? ({ '--pui-pin-offset': `${pinnedOffset}px` } as CSSProperties)
                            : undefined
                        }
                      >
                        {column.cell(row)}
                      </TableCell>
                    )
                  })}
                </TableRow>
              )
            })}
          </TableBody>
        </Table>
      </TableRegion>
    </div>
  )
}
