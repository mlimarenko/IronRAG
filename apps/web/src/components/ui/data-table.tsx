import {
  useEffect,
  useLayoutEffect,
  useRef,
  type MouseEvent,
  type ReactNode,
  type Ref,
} from 'react'
import { Button } from './button'
import { classes } from './classes'
import { ColumnFilter, type TableColumnFilter, type TableFilterLabels } from './data-table-filter'
import { Checkbox } from './checkbox'
import { Popover, PopoverContent, PopoverTrigger } from './popover'
import { updateScrollEdges } from './scroll-edges'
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

export type TableSortDirection = 'ascending' | 'descending'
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
}

export interface DataTableLabels extends TableFilterLabels {
  sort: (column: string, next: TableSortDirection | undefined) => string
  columns: string
  clearAll: string
  selectPage: string
  selectRow: (key: string) => string
}

export interface DataTableSelection<Row> {
  selected: ReadonlySet<string>
  onChange: (keys: Set<string>) => void
  canSelect?: (row: Row) => boolean
  actions?: ReactNode
}

export interface DataTableRowActivation<Row> {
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
  visibility?: { hidden: ReadonlySet<string>; onChange: (ids: Set<string>) => void }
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

export function DataTable<Row>({
  columns,
  rows,
  rowKey,
  label,
  labels,
  sort,
  onSortChange,
  onClearAll,
  visibility,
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
  const active = columns.filter((column) => column.filter?.selected.length)
  const visible = columns.filter(
    (column, index) =>
      index === 0 ||
      column.required ||
      sort?.column === column.id ||
      column.filter?.selected.length ||
      !visibility?.hidden.has(column.id),
  )
  const hasColumnControl =
    visibility && columns.some((column, index) => index > 0 && !column.required)
  const selectableKeys = selection
    ? rows.filter((row) => selection.canSelect?.(row) !== false).map(rowKey)
    : []
  const selectedOnPage = selectableKeys.filter((key) => selection?.selected.has(key)).length
  const stateContent = state?.content ?? empty

  useLayoutEffect(() => {
    if (previousPageKey.current === pageKey) return
    previousPageKey.current = pageKey
    if (region.current) region.current.scrollTop = 0
  }, [pageKey])

  useEffect(() => {
    const viewport = region.current
    const grid = table.current
    const header = grid?.tHead
    if (!viewport || !grid || !header) return

    const updateEdges = () => updateScrollEdges(viewport)
    const resize = new ResizeObserver(() => {
      viewport.style.scrollPaddingBlockStart = `${header.offsetHeight + 4}px`
      const active = viewport.ownerDocument.activeElement
      if (
        active?.matches(':focus-visible') &&
        grid.contains(active) &&
        !viewport.matches(':active')
      ) {
        active.scrollIntoView?.({ inline: 'nearest', block: 'nearest', behavior: 'instant' })
      }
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
    const trigger = id && !visibility?.hidden.has(id) ? headerControls.current.get(id) : undefined
    ;(trigger ?? region.current)?.focus()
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
              <PopoverContent className="pui-table-popover" aria-label={labels.columns} align="end">
                <strong>{labels.columns}</strong>
                <fieldset className="pui-table-popover__options" aria-label={labels.columns}>
                  {columns.map((column, index) => (
                    <label className="pui-table-popover__option" key={column.id}>
                      <Checkbox
                        checked={visible.includes(column)}
                        disabled={
                          index === 0 ||
                          column.required ||
                          sort?.column === column.id ||
                          Boolean(column.filter?.selected.length)
                        }
                        onCheckedChange={(checked) => {
                          const next = new Set(visibility.hidden)
                          if (checked === true) next.delete(column.id)
                          else next.add(column.id)
                          visibility.onChange(next)
                        }}
                      />
                      {column.header}
                    </label>
                  ))}
                </fieldset>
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
        aria-busy={state?.kind === 'loading'}
      >
        <Table ref={table} className="pui-data-table__table">
          <TableCaption className="pui-data-table__caption">{label}</TableCaption>
          <TableHeader>
            <TableRow>
              {selection && (
                <TableHead scope="col" className="pui-data-table__selection">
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
                return (
                  <TableHead
                    key={column.id}
                    scope="col"
                    data-align={column.align}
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
                          filter={column.filter}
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
                  data-selected={selected || undefined}
                  data-activatable={activation ? true : undefined}
                  onClick={activation ? (event) => activateRow(event, row) : undefined}
                >
                  {selection && (
                    <TableCell className="pui-data-table__selection">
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
                  {visible.map((column) => (
                    <TableCell key={column.id} data-align={column.align}>
                      {column.cell(row)}
                    </TableCell>
                  ))}
                </TableRow>
              )
            })}
          </TableBody>
        </Table>
      </TableRegion>
    </div>
  )
}
