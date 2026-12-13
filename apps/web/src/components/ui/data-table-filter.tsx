import { useState, type ReactNode, type Ref } from 'react'
import { Button } from './button'
import { Checkbox } from './checkbox'
import { SearchBox } from './field'
import { Popover, PopoverContent, PopoverTrigger } from './popover'

export interface TableFilterOption {
  value: string
  label: string
  count?: number
  searchText?: string
}

export type TableColumnFilterChange = { type: 'toggle'; value: string } | { type: 'clear' }

export interface TableColumnFilter {
  selected: readonly string[]
  options: readonly TableFilterOption[]
  onChange: (values: string[], change: TableColumnFilterChange) => void
  searchable?: boolean
  onSearch?: (query: string) => void
  onOpenChange?: (open: boolean) => void
  selectedLabel?: (value: string) => string
  state?: { kind: 'loading' | 'error'; message: ReactNode }
  loadMore?: { label: string; onClick: () => void; pending?: boolean }
}

export interface TableFilterLabels {
  filter: (column: string, count: number) => string
  search: string
  noOptions: string
  clear: (column: string) => string
}

export function ColumnFilter({
  column,
  filter,
  labels,
  triggerRef,
}: {
  column: string
  filter: TableColumnFilter
  labels: TableFilterLabels
  triggerRef: Ref<HTMLButtonElement>
}) {
  const [query, setQuery] = useState('')
  const selected = new Set(filter.selected)
  const showSearch =
    filter.searchable ?? Boolean(filter.onSearch || filter.options.length > 7 || query)
  const available = new Map(filter.options.map((option) => [option.value, option]))
  const search = query.trim().toLocaleLowerCase()
  const shown = filter.onSearch
    ? filter.options
    : filter.options.filter((option) =>
        [option.label, option.searchText].some((text) =>
          text?.toLocaleLowerCase().includes(search),
        ),
      )
  const shownValues = new Set(shown.map((option) => option.value))
  const retained: TableFilterOption[] = filter.selected
    .filter((value) => !shownValues.has(value))
    .map(
      (value) => available.get(value) ?? { value, label: filter.selectedLabel?.(value) ?? value },
    )

  function updateSearch(value: string) {
    setQuery(value)
    filter.onSearch?.(value)
  }

  function toggle(value: string) {
    filter.onChange(
      selected.has(value)
        ? filter.selected.filter((item) => item !== value)
        : [...filter.selected, value],
      { type: 'toggle', value },
    )
  }

  return (
    <Popover
      onOpenChange={(open) => {
        if (!open && query) updateSearch('')
        filter.onOpenChange?.(open)
      }}
    >
      <PopoverTrigger asChild>
        <Button
          ref={triggerRef}
          type="button"
          variant={selected.size ? 'secondary' : 'ghost'}
          size="icon-sm"
          className="pui-data-table__filter-trigger"
          aria-label={labels.filter(column, selected.size)}
        >
          <span className="pui-data-table__funnel" aria-hidden="true" />
          {selected.size > 0 && <span aria-hidden="true">{selected.size}</span>}
        </Button>
      </PopoverTrigger>
      <PopoverContent className="pui-table-popover" align="start" aria-label={column}>
        <strong>{column}</strong>
        {showSearch && (
          <SearchBox placeholder={labels.search} value={query} onChange={updateSearch} />
        )}
        <fieldset className="pui-table-popover__options" aria-label={column}>
          {[...retained, ...shown].map((option) => (
            <label className="pui-table-popover__option" key={option.value}>
              <Checkbox
                checked={selected.has(option.value)}
                onCheckedChange={() => toggle(option.value)}
              />
              <span>{option.label}</span>
              {option.count != null && <small>{option.count}</small>}
            </label>
          ))}
          {!filter.state && !retained.length && !shown.length && <p>{labels.noOptions}</p>}
        </fieldset>
        {filter.state && (
          <div role={filter.state.kind === 'error' ? 'alert' : 'status'}>
            {filter.state.message}
          </div>
        )}
        {(filter.loadMore || selected.size > 0) && (
          <div className="pui-table-popover__actions">
            {filter.loadMore && (
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={filter.loadMore.pending}
                onClick={filter.loadMore.onClick}
              >
                {filter.loadMore.label}
              </Button>
            )}
            {selected.size > 0 && (
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={() => filter.onChange([], { type: 'clear' })}
              >
                {labels.clear(column)}
              </Button>
            )}
          </div>
        )}
      </PopoverContent>
    </Popover>
  )
}
