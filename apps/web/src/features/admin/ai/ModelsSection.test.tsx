import { fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, expect, it, vi } from 'vitest'
import i18n from '@/shared/i18n'
import { chooseOption } from '@/shared/test/chooseOption'
import type { AIProvider } from '@/shared/types'
import type { AdminModelOption } from '../model/aiAdapter'
import { ModelsSection } from './ModelsSection'

const mutations = vi.hoisted(() => ({
  modelCreate: { isPending: false, mutateAsync: vi.fn() },
  modelUpdate: { isPending: false, mutateAsync: vi.fn() },
  modelDelete: { isPending: false, mutateAsync: vi.fn() },
}))
vi.mock('./api', () => ({
  useAiAdminMutations: () => mutations,
  useModelDetail: () => detail,
}))
vi.mock('@/shared/contexts/app-context', () => ({ useApp: () => ({ locale: 'en' }) }))

const model: AdminModelOption = {
  id: 'm',
  providerCatalogId: 'p',
  modelName: 'Model',
  allowedBindingPurposes: [],
  availabilityState: 'available',
  availableAccountIds: [],
  seeded: false,
  reasoningCapability: { state: 'unconfirmed' },
  pricing: null,
}

const detail = {
  data: model,
  isFetching: false,
  isError: false,
  refetch: vi.fn(),
}

beforeEach(async () => {
  vi.clearAllMocks()
  Object.assign(detail, { data: model, isFetching: false, isError: false })
  await i18n.changeLanguage('en')
})

it('requires a provider and submits the selected provider when creating a model', async () => {
  const user = userEvent.setup()
  const provider = { id: 'p', displayName: 'Provider' } as AIProvider
  render(<ModelsSection models={[]} providers={[provider]} />)
  await user.click(screen.getByRole('button', { name: 'Add model' }))
  const dialog = screen.getByRole('dialog')
  const select = within(dialog).getByRole('combobox', { name: 'Provider' })
  expect(select).toHaveTextContent('Select provider')
  await chooseOption(user, select, 'Provider')
  await user.type(within(dialog).getByRole('textbox', { name: 'Model' }), 'example')
  await user.click(within(dialog).getByRole('button', { name: 'Save' }))
  expect(mutations.modelCreate.mutateAsync).toHaveBeenCalledWith(
    expect.objectContaining({ providerCatalogId: 'p', modelName: 'example' }),
  )
})

it('waits for the selected model and never replaces its current rate with a stale list value', async () => {
  const user = userEvent.setup()
  const section = () => <ModelsSection models={[model]} providers={[]} />
  detail.isFetching = true
  const { rerender } = render(section())
  await user.click(screen.getByRole('button', { name: /Edit: Model/ }))
  const save = screen.getByRole('button', { name: 'Save' })
  expect(save).toBeDisabled()
  detail.isFetching = false
  detail.isError = true
  rerender(section())
  expect(save).toBeDisabled()
  await user.click(screen.getByRole('button', { name: 'Try again' }))
  expect(detail.refetch).toHaveBeenCalledOnce()
  expect(mutations.modelUpdate.mutateAsync).not.toHaveBeenCalled()
  detail.isError = false
  detail.data = { ...model, id: 'another' }
  rerender(section())
  expect(save).toBeDisabled()
  const pricing = { currencyCode: 'EUR', inputPricePer1m: '0.00000001', outputPricePer1m: '2' }
  detail.data = { ...model, pricing }
  rerender(section())
  expect(screen.getByRole('textbox', { name: 'Input price per 1M' })).toHaveValue(
    pricing.inputPricePer1m,
  )
  await chooseOption(user, screen.getByRole('combobox', { name: 'State' }), 'Preview')
  await user.click(save)
  expect(mutations.modelUpdate.mutateAsync).toHaveBeenCalledWith(
    expect.objectContaining({
      id: model.id,
      body: expect.objectContaining({
        lifecycleState: 'preview',
        pricing: expect.objectContaining(pricing),
      }),
    }),
  )
})

it('sends null when saving an unpriced model and preserves an explicit zero', async () => {
  render(<ModelsSection models={[model]} providers={[]} />)
  fireEvent.click(screen.getByRole('button', { name: /Edit: Model/ }))
  let dialog = screen.getByRole('dialog')
  expect(within(dialog).getByRole('checkbox', { name: 'Pricing' })).not.toBeChecked()
  fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }))
  await waitFor(() =>
    expect(mutations.modelUpdate.mutateAsync).toHaveBeenCalledWith(
      expect.objectContaining({ id: 'm', body: expect.objectContaining({ pricing: null }) }),
    ),
  )
  fireEvent.click(screen.getByRole('button', { name: /Edit: Model/ }))
  dialog = screen.getByRole('dialog')
  fireEvent.click(within(dialog).getByRole('checkbox', { name: 'Pricing' }))
  const input = within(dialog).getByRole('textbox', { name: 'Input price per 1M' })
  expect(input).toBeEnabled()
  expect(input).not.toHaveAttribute('readonly')
  expect(input).toBeInvalid()
  fireEvent.change(input, { target: { value: '0.000000001' } })
  expect(input).toHaveValue('0.000000001')
  expect(input).toBeInvalid()
  fireEvent.change(input, { target: { value: '' } })
  fireEvent.click(within(dialog).getByRole('checkbox', { name: 'Long-context pricing' }))
  const threshold = within(dialog).getByRole('spinbutton', { name: 'Threshold tokens' })
  expect(threshold).toBeEnabled()
  expect(threshold).not.toHaveAttribute('readonly')
  fireEvent.change(threshold, { target: { value: '0' } })
  expect(threshold).toHaveValue(0)
  expect(threshold).toBeInvalid()
  fireEvent.click(within(dialog).getByRole('checkbox', { name: 'Long-context pricing' }))
  const inputPrice = within(dialog).getByRole('textbox', { name: 'Input price per 1M' })
  expect(inputPrice).toBeEnabled()
  expect(inputPrice).not.toHaveAttribute('readonly')
  fireEvent.change(inputPrice, { target: { value: '0' } })
  const outputPrice = within(dialog).getByRole('textbox', { name: 'Output price per 1M' })
  expect(outputPrice).toBeEnabled()
  expect(outputPrice).not.toHaveAttribute('readonly')
  fireEvent.change(outputPrice, { target: { value: '0' } })
  fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }))
  await waitFor(() =>
    expect(mutations.modelUpdate.mutateAsync).toHaveBeenLastCalledWith(
      expect.objectContaining({
        id: 'm',
        body: expect.objectContaining({
          pricing: {
            currencyCode: 'USD',
            inputPricePer1m: '0',
            outputPricePer1m: '0',
            cachedInputPricePer1m: null,
            cacheWriteInputPricePer1m: null,
          },
        }),
      }),
    ),
  )
})
