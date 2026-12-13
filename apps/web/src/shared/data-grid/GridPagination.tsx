import { Select } from '@/components/ui'
import { ChevronLeft, ChevronRight } from 'lucide-react'
import { Fragment, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { ActionGroup, Button, IconButton } from '@/shared/ui'
import type { GridNavigation } from './types'

interface GridPaginationProps extends GridNavigation {
  label: string
  total: number | null
  pageSize: number
  pageSizeOptions: readonly number[]
  onPageSize: (pageSize: number) => void
  pending: boolean
}

/**
 * Keep the first and last available pages, the current page and its neighbours;
 * the caller has already limited the list to pages it can open, so a gap here
 * only shortens the row, never hides a page the chain could not reach anyway.
 */
function compactPageTargets(currentPage: number, targets: readonly number[]): number[] {
  if (targets.length <= 7) return [...targets]
  const first = targets[0]!
  const last = targets[targets.length - 1]!
  const keep = new Set<number>([first, last])
  for (let page = currentPage - 1; page <= currentPage + 1; page += 1) {
    if (targets.includes(page)) keep.add(page)
  }
  if (!targets.includes(currentPage)) {
    const nearest = targets.reduce(
      (best, page) => (Math.abs(page - currentPage) < Math.abs(best - currentPage) ? page : best),
      first,
    )
    keep.add(nearest)
  }
  return targets.filter((page) => keep.has(page))
}

/**
 * Footer of every grid: the page size, the way back and forward, and the page
 * numbers the caller proved. A cursor chain never shows a page the server did
 * not offer, so numbered pages appear only where `pageTargets` names them.
 */
export function GridPagination({
  label,
  total,
  shown,
  canPrevious,
  canNext,
  onPrevious,
  onNext,
  page,
  pageTargets,
  onPage,
  pageSize,
  pageSizeOptions,
  onPageSize,
  pending,
}: Readonly<GridPaginationProps>) {
  const { t } = useTranslation()
  const sizes = pageSizeOptions.includes(pageSize)
    ? pageSizeOptions
    : [...pageSizeOptions, pageSize].sort((left, right) => left - right)
  const targets =
    page != null && pageTargets != null && pageTargets.length > 1
      ? compactPageTargets(page, pageTargets)
      : undefined
  const showNumbers = targets !== undefined
  const showArrows = canPrevious || canNext || showNumbers
  const showSize =
    sizes.length > 1 && (showArrows || (total ?? shown?.to ?? 0) > Math.min(...sizes))
  // The pending rows and the requested cursor may refer to different pages.
  const [controls, setControls] = useState({
    size: !pending && showSize,
    arrows: !pending && showArrows,
    numbers: !pending && showNumbers,
  })
  if (
    !pending &&
    (controls.size !== showSize ||
      controls.arrows !== showArrows ||
      controls.numbers !== showNumbers)
  ) {
    setControls({ size: showSize, arrows: showArrows, numbers: showNumbers })
  }

  if (!controls.size && !controls.arrows) return null

  const move = (step: -1 | 1) => {
    if (pending) return
    if (step === -1) {
      if (canPrevious) onPrevious()
    } else if (canNext) {
      onNext()
    }
  }

  return (
    <nav className="data-grid__pagination" aria-label={label} aria-busy={pending}>
      {controls.size && (
        <label className="data-grid__page-size">
          {t('dataGrid.pageSize')}
          <Select
            value={String(pageSize)}
            options={sizes.map((size) => ({ value: String(size), label: String(size) }))}
            pending={pending}
            onValueChange={(size) => onPageSize(Number(size))}
          />
        </label>
      )}
      {controls.arrows && (
        <ActionGroup className="data-grid__page-navigation">
          <IconButton
            className="data-grid__previous"
            variant="outline"
            label={t('dataGrid.previous')}
            aria-disabled={pending || !canPrevious || undefined}
            onClick={() => move(-1)}
          >
            <ChevronLeft aria-hidden="true" />
          </IconButton>
          {controls.numbers && targets && (
            <div className="data-grid__page-numbers" role="group" aria-label={t('dataGrid.pages')}>
              {targets.map((target, index) => {
                const previous = targets[index - 1]
                return (
                  <Fragment key={target}>
                    {previous !== undefined && target - previous > 1 && (
                      <span className="data-grid__page-gap" aria-hidden="true">
                        …
                      </span>
                    )}
                    <Button
                      size="sm"
                      variant={target === page ? 'default' : 'outline'}
                      aria-current={target === page ? 'page' : undefined}
                      aria-label={t('dataGrid.pageNumber', { page: target })}
                      aria-disabled={pending || undefined}
                      onClick={() => {
                        if (!pending && target !== page) onPage?.(target)
                      }}
                    >
                      {target}
                    </Button>
                  </Fragment>
                )
              })}
            </div>
          )}
          <IconButton
            variant="outline"
            label={t('dataGrid.next')}
            aria-disabled={pending || !canNext || undefined}
            onClick={() => move(1)}
          >
            <ChevronRight aria-hidden="true" />
          </IconButton>
        </ActionGroup>
      )}
    </nav>
  )
}
