import { describe, expect, it } from 'vitest'
import i18n from '@/shared/i18n'
import { EMPTY_MODEL_FORM, formFromModel, pricingFromForm } from './modelForm'
import { formatModelPricing } from './labels'
import type { AdminModelOption } from '../model/aiAdapter'

describe('model pricing', () => {
  it('round trips absent pricing and explicit zero independently', () => {
    const model = { pricing: null, allowedBindingPurposes: [] } as unknown as AdminModelOption
    expect(pricingFromForm(formFromModel(model))).toBeNull()
    const zero = { currencyCode: 'USD', inputPricePer1m: '0', outputPricePer1m: '0' }
    const form = formFromModel({ ...model, pricing: zero })
    expect(pricingFromForm(form)).toEqual({
      ...zero,
      cachedInputPricePer1m: null,
      cacheWriteInputPricePer1m: null,
    })
    expect(pricingFromForm(EMPTY_MODEL_FORM)).toBeNull()
    expect(formatModelPricing(null, 'en', i18n.t)).toBe(i18n.t('admin.aiPanel.pricing.notSet'))
    expect(formatModelPricing(zero, 'en', i18n.t)).not.toBe(i18n.t('admin.aiPanel.pricing.notSet'))
    expect(formatModelPricing({ ...zero, inputPricePer1m: '0.00000001' }, 'en', i18n.t)).toContain(
      '0.00000001',
    )
  })
})
