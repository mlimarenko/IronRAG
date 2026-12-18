import type { TFunction } from 'i18next'

// Cost roll-up shape shared by the documents and admin cost surfaces. Mirrors
// the backend cost envelope (see costCoverage.ts for the coverage semantics).
// `costRollupFreshness` is a *freshness* fact, independent of the pricing
// `costCoverage`: while `reconciling` the backend withholds every value field,
// so each value is optional/null and a missing one is "not known yet", never
// zero.
export type CostSummary = {
  costRollupFreshness: 'current' | 'reconciling'
  totalCost?: string | null
  currencyCode?: string | null
  providerCallCount?: number | null
  unpricedProviderCallCount?: number | null
  costCoverage?: 'complete' | 'partial' | 'unknown' | null
}

export function formatNumber(value: number, locale = 'en') {
  return new Intl.NumberFormat(locale).format(value)
}

export function createDateFormatter(locale = 'en', options?: Intl.DateTimeFormatOptions) {
  return new Intl.DateTimeFormat(locale, options ?? { dateStyle: 'medium', timeStyle: 'short' })
}

export function formatDate(value: string, locale = 'en', options?: Intl.DateTimeFormatOptions) {
  return createDateFormatter(locale, options).format(new Date(value))
}

/// Renders an instant as "5 minutes ago", flooring anything under a minute to
/// `justNowLabel`.
///
/// Second-level output re-renders with every poll: the dashboard refreshes its
/// aggregate every 2.5s and stamps `recomputedAt` server-side, so the label
/// counted seconds and flipped between past and future on the smallest clock
/// skew between the browser and the API. A minute floor is the coarsest unit
/// that never lies about the value it shows, and it makes the label stand
/// still.
export function formatRelative(value: string, locale: string, justNowLabel: string) {
  const seconds = Math.round((new Date(value).getTime() - Date.now()) / 1000)
  if (Math.abs(seconds) < 60) return justNowLabel
  const units: Array<[Intl.RelativeTimeFormatUnit, number]> = [
    ['day', 86400],
    ['hour', 3600],
    ['minute', 60],
  ]
  const [unit, size] = units.find(([, threshold]) => Math.abs(seconds) >= threshold) ?? [
    'minute',
    60,
  ]
  return new Intl.RelativeTimeFormat(locale, { numeric: 'auto' }).format(
    Math.round(seconds / size),
    unit,
  )
}

/** Publication size: absence is not a measured zero-byte file. */
export function formatDocumentSize(fileSize: number | null | undefined): string {
  if (fileSize == null) return '—'
  if (fileSize === 0) return '0 B'
  return formatBytes(fileSize)
}

export function formatBytes(value: number) {
  // Connector-ingested documents carry no byte size; "0 B" reads as a broken
  // file rather than "unknown", so render nothing measurable instead.
  if (!Number.isFinite(value) || value <= 0) return ''
  if (value < 1024) return `${value} B`
  const units = ['KB', 'MB', 'GB']
  let size = value / 1024
  let unit = units[0]!
  for (let index = 1; size >= 1024 && index < units.length; index += 1) {
    size /= 1024
    unit = units[index]!
  }
  return `${size.toFixed(size >= 10 ? 0 : 1)} ${unit}`
}

export function hasKnownCost(
  summary: CostSummary | null,
): summary is CostSummary & { totalCost: string; currencyCode: string } {
  return Boolean(
    summary?.costRollupFreshness === 'current' &&
    summary.totalCost &&
    summary.currencyCode &&
    summary.costCoverage !== 'unknown',
  )
}

/**
 * The one phrase for a count of provider calls that carry no price. The numeric
 * count still drives the shared i18n plural form; `formattedCount` is the same
 * value with the locale's group separators, so the visible label matches every
 * other count on the page.
 */
export function formatUnpricedCalls(count: number, t: TFunction, locale: string): string {
  return t('documents.unpricedCalls', {
    count,
    formattedCount: formatNumber(count, locale),
  })
}

/**
 * The distinct noun phrases the shared plural label renders, without the count.
 * Search and facet parsing match fragments against these forms, so the only
 * label vocabulary stays in the translation.
 */
export function unpricedCallsLabelForms(t: TFunction, locale: string): string[] {
  const forms = new Set<string>()
  // One sample per grammatical number the application's locales select:
  // English one/other and Russian one/few/many.
  for (const count of [1, 2, 5, 11, 21]) {
    const form = formatUnpricedCalls(count, t, locale)
      .replace(/^\d+\s+/u, '')
      .trim()
    if (form) forms.add(form)
  }
  return [...forms]
}

/** A cost split into the primary amount and the coverage note it implies. */
export type CostParts = Readonly<{
  amount: string
  note: string | null
  unknown: boolean
}>

/**
 * The primary amount and the partial-coverage note as separate values. A card
 * can print the amount at headline size and the note as supporting text instead
 * of squeezing both into one oversized line.
 */
export function formatCostParts(
  summary: CostSummary | null,
  unknownLabel: string,
  unpricedCallsLabel: (count: number) => string,
  locale: string,
  maximumFractionDigits = 2,
): CostParts {
  if (!hasKnownCost(summary)) return { amount: unknownLabel, note: null, unknown: true }
  const amount = formatCurrencyAmount(
    summary.totalCost,
    summary.currencyCode,
    locale,
    maximumFractionDigits,
  )
  const partial = summary.costCoverage === 'partial'
  return {
    amount: partial ? `\u2265 ${amount}` : amount,
    note: partial ? unpricedCallsLabel(summary.unpricedProviderCallCount ?? 0) : null,
    unknown: false,
  }
}

export function formatCost(
  summary: CostSummary | null,
  unknownLabel: string,
  unpricedCallsLabel: (count: number) => string,
  locale: string,
  maximumFractionDigits = 2,
) {
  const parts = formatCostParts(
    summary,
    unknownLabel,
    unpricedCallsLabel,
    locale,
    maximumFractionDigits,
  )
  return parts.note ? `${parts.amount} \u00b7 ${parts.note}` : parts.amount
}

/**
 * The one formula behind every cost amount this UI prints. The number is always
 * two decimal places, half-up, computed from the exact decimal source string
 * through `Intl` with an explicit currency — never `Number(...)` of the raw cost
 * and never a page-locale float. `maximumFractionDigits` lets the model-price
 * surface keep its finer precision without a second formatter. `currencyDisplay:
 * 'code'` keeps a non-USD amount unambiguous (never a bare `$`), and the
 * currency code the server reported is always printed, never a guessed one.
 */
export function formatCurrencyAmount(
  amount: string,
  currencyCode: string,
  locale: string,
  maximumFractionDigits = 2,
): string {
  const numeric = new Intl.NumberFormat(locale, {
    style: 'currency',
    currency: currencyCode,
    currencyDisplay: 'code',
    maximumFractionDigits,
    // ECMA-402 formats decimal strings without binary-float conversion. TypeScript
    // still declares only number/bigint here; this assertion changes no runtime value.
  }).format(amount as unknown as number)
  // Intl may use a non-breaking space; keep the reader's dimensions stable.
  return numeric.replaceAll('\u00a0', ' ')
}

/** Join metadata fragments with a dot separator, skipping empty ones. */
export function metaLine(...parts: Array<string | null | undefined>): string {
  return parts.filter((part): part is string => Boolean(part?.trim())).join(' · ')
}
