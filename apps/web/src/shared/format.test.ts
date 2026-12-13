import { describe, expect, it } from 'vitest'

import i18n from '@/shared/i18n'
import {
  formatRelative,
  formatCost,
  formatCostParts,
  formatDocumentSize,
  formatUnpricedCalls,
} from './format'

const unpriced = (locale: 'en' | 'ru', count: number) =>
  formatUnpricedCalls(count, i18n.getFixedT(locale), locale)

describe('formatUnpricedCalls', () => {
  it('selects the Russian grammatical number for the displayed count', () => {
    expect(unpriced('ru', 1)).toBe('1 вызов без цены')
    expect(unpriced('ru', 2)).toBe('2 вызова без цены')
    expect(unpriced('ru', 5)).toBe('5 вызовов без цены')
    expect(unpriced('ru', 11)).toBe('11 вызовов без цены')
    expect(unpriced('ru', 21)).toBe('21 вызов без цены')
    expect(unpriced('ru', 171)).toBe('171 вызов без цены')
  })

  it('selects the English singular and plural for the displayed count', () => {
    for (const count of [2, 5, 11, 21, 171]) {
      expect(unpriced('en', count)).toBe(`${count} unpriced calls`)
    }
    expect(unpriced('en', 1)).toBe('1 unpriced call')
  })

  it('groups the displayed count with the locale separator', () => {
    expect(unpriced('en', 12_567)).toBe('12,567 unpriced calls')
    expect(unpriced('ru', 12_567)).toMatch(/^12[\s\u00a0\u202f]567 вызовов без цены$/u)
  })
})

describe('formatCostParts', () => {
  it('separates the amount from the partial-coverage note', () => {
    const parts = formatCostParts(
      {
        costCoverage: 'partial',
        costRollupFreshness: 'current',
        totalCost: '720.45',
        currencyCode: 'USD',
        providerCallCount: 875_740,
        unpricedProviderCallCount: 12_567,
      },
      'unknown',
      (count) => formatUnpricedCalls(count, i18n.getFixedT('en'), 'en'),
      'en',
    )
    expect(parts.amount).toBe('\u2265 USD 720.45')
    expect(parts.note).toBe('12,567 unpriced calls')
    expect(parts.unknown).toBe(false)
  })

  it('has no note when the coverage is complete or unknown', () => {
    const complete = formatCostParts(
      {
        costCoverage: 'complete',
        costRollupFreshness: 'current',
        totalCost: '1.5',
        currencyCode: 'USD',
        providerCallCount: 1,
        unpricedProviderCallCount: 0,
      },
      'unknown',
      (count) => `${count} unpriced`,
      'en',
    )
    expect(complete).toEqual({ amount: 'USD 1.50', note: null, unknown: false })
    expect(formatCostParts(null, 'unknown', (count) => `${count} unpriced`, 'en')).toEqual({
      amount: 'unknown',
      note: null,
      unknown: true,
    })
  })
})

describe('formatDocumentSize', () => {
  it.each([null, undefined])('renders absent size %s without claiming zero bytes', (size) => {
    expect(formatDocumentSize(size)).toBe('—')
  })
  it('renders actual zero bytes separately from a missing publication size', () => {
    expect(formatDocumentSize(0)).toBe('0 B')
    expect(formatDocumentSize(1024)).toBe('1.0 KB')
  })
})

describe('formatCost decimal source', () => {
  it('does not change digits above the floating-point integer precision limit', () => {
    expect(
      formatCost(
        {
          costCoverage: 'complete',
          costRollupFreshness: 'current',
          totalCost: '9007199254740993.01',
          currencyCode: 'USD',
          providerCallCount: 1,
          unpricedProviderCallCount: 0,
        },
        'unknown',
        (count: number) => `${count} unpriced`,
        'en',
      ),
    ).toBe('USD 9,007,199,254,740,993.01')
  })

  it('replaces every Intl non-breaking space with an ASCII space, not just the first', () => {
    const formatted = formatCost(
      {
        costCoverage: 'complete',
        costRollupFreshness: 'current',
        totalCost: '1234567.5',
        currencyCode: 'USD',
        providerCallCount: 1,
        unpricedProviderCallCount: 0,
      },
      'unknown',
      (count: number) => `${count} unpriced`,
      'ru',
    )
    expect(formatted).not.toContain('\u00a0')
    expect(formatted).toBe('1 234 567,50 USD')
  })

  it('withholds a reconciling read instead of fabricating a zero amount', () => {
    expect(
      formatCost(
        {
          costCoverage: null,
          costRollupFreshness: 'reconciling',
          totalCost: null,
          currencyCode: null,
          providerCallCount: null,
          unpricedProviderCallCount: null,
        },
        'unknown',
        (count: number) => `${count} unpriced`,
        'en',
      ),
    ).toBe('unknown')
  })
})

describe('formatRelative', () => {
  /// The dashboard re-reads its aggregate every 2.5s and the API stamps the
  /// recompute time server-side, so a second-level label counted down, jumped
  /// back up, and flipped between "in 4 seconds" and "4 seconds ago" on the
  /// smallest clock difference between browser and server. It blinked on every
  /// poll and told the reader nothing.
  it('floors anything inside a minute to the just-now label, in both directions', () => {
    const now = Date.now()
    for (const offsetMs of [0, 5_000, 59_000, -5_000, -59_000]) {
      expect(formatRelative(new Date(now + offsetMs).toISOString(), 'en', 'just now')).toBe(
        'just now',
      )
    }
  })

  it('keeps counting once the gap reaches a minute', () => {
    const now = Date.now()
    expect(formatRelative(new Date(now - 61_000).toISOString(), 'en', 'just now')).toBe(
      '1 minute ago',
    )
    expect(formatRelative(new Date(now - 7_200_000).toISOString(), 'en', 'just now')).toBe(
      '2 hours ago',
    )
  })
})
