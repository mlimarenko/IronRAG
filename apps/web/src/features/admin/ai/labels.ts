import type { TFunction } from 'i18next'

import type { ModelPricing } from '@/shared/api/generated'
import { formatCurrencyAmount } from '@/shared/format'
import type { AIScopeKind } from '@/shared/types'

export function aiScopeLabel(scope: AIScopeKind, t: TFunction): string {
  return t(`admin.aiPanel.scopeNames.${scope}`)
}

export function formatModelPricing(
  pricing: ModelPricing | null | undefined,
  locale: string,
  t: TFunction,
): string {
  if (!pricing) return t('admin.aiPanel.pricing.notSet')
  const input = Number(pricing.inputPricePer1m)
  const output = Number(pricing.outputPricePer1m)
  if (!Number.isFinite(input) || !Number.isFinite(output)) {
    return t('admin.aiPanel.pricing.notSet')
  }

  const format = (amount: string) => formatCurrencyAmount(amount, pricing.currencyCode, locale, 8)
  return t('admin.aiPanel.pricing.summary', {
    input: format(pricing.inputPricePer1m),
    output: format(pricing.outputPricePer1m),
  })
}
