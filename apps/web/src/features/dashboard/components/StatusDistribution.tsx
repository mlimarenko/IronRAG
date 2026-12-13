import { PopoverClose } from '@/components/ui'
import { ChevronDown } from 'lucide-react'
import { useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router-dom'

import { DetailPopover } from '@/shared/ui'
import { formatNumber } from '@/shared/format'
import type { Locale } from '@/shared/types'

export type StatusSegment = Readonly<{
  status: string
  label: string
  count: number
  href: string
}>

export function StatusDistribution({
  label,
  hint,
  total,
  segments,
  shortcut,
  emptyText,
  locale,
}: Readonly<{
  label: string
  hint: string
  total: number
  segments: readonly StatusSegment[]
  shortcut?: Pick<StatusSegment, 'href' | 'label'> | undefined
  emptyText: string
  locale: Locale
}>) {
  const { t } = useTranslation()
  const [hovered, setHovered] = useState<string>()
  const firstLink = useRef<HTMLAnchorElement>(null)

  if (total === 0) {
    return (
      <div className="dashboard-distribution-empty">
        <strong>{label}</strong>
        <span>{emptyText}</span>
      </div>
    )
  }

  const number = (count: number) => formatNumber(count, locale)
  const percent = new Intl.NumberFormat(locale, { style: 'percent', maximumFractionDigits: 1 })
  const share = (count: number) => {
    const ratio = count / total
    if (ratio > 0 && ratio < 0.001) return `<${percent.format(0.001)}`
    if (ratio < 1 && ratio > 0.999) return `>${percent.format(0.999)}`
    return percent.format(ratio)
  }
  const primary = segments[0]?.count ?? 0
  const active = segments.filter(({ count }) => count > 0)
  const segment = active.find((item) => item.status === hovered)
  const tooltip = segment
    ? `${segment.label}: ${number(segment.count)} (${share(segment.count)})`
    : hint

  return (
    <DetailPopover
      hint={tooltip}
      trigger={
        <button type="button" className="dashboard-distribution-trigger">
          <span className="dashboard-distribution-label">
            <strong>{label}</strong>{' '}
            <span>
              {t('dashboard.ratio', { value: number(primary), total: number(total) })}
              <ChevronDown size={16} aria-hidden="true" />
            </span>
          </span>
          <span
            className="dashboard-distribution-track"
            aria-hidden="true"
            onPointerLeave={() => setHovered(undefined)}
          >
            {active.map((item) => (
              <span
                key={item.status}
                className="dashboard-distribution-segment"
                data-status={item.status}
                style={{ width: `${(item.count / total) * 100}%` }}
                onPointerEnter={() => setHovered(item.status)}
              />
            ))}
          </span>
        </button>
      }
      align="start"
      aria-label={label}
      className="dashboard-distribution-popover"
      onOpenAutoFocus={(event) => {
        if (!firstLink.current) return
        event.preventDefault()
        firstLink.current.focus()
      }}
    >
      <ul className="dashboard-distribution-details">
        {active.map((segment, index) => (
          <li key={segment.status}>
            <PopoverClose asChild>
              <Link ref={index === 0 ? firstLink : null} to={segment.href}>
                <span
                  className="dashboard-distribution-segment"
                  data-status={segment.status}
                  aria-hidden="true"
                />
                <span>{segment.label}</span>
                <strong>{number(segment.count)}</strong>
                <span className="dashboard-distribution-share">{share(segment.count)}</span>
              </Link>
            </PopoverClose>
          </li>
        ))}
      </ul>
      {shortcut && (
        <PopoverClose asChild>
          <Link className="dashboard-distribution-shortcut" to={shortcut.href}>
            {shortcut.label}
          </Link>
        </PopoverClose>
      )}
      <p>{hint}</p>
    </DetailPopover>
  )
}
