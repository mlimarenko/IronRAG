import { Checkbox, CheckboxGroup, Field, Select, TextField } from '@/components/ui'
import { Plus } from 'lucide-react'
import { useId, useState, type FormEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'

import { useApp } from '@/shared/contexts/app-context'
import { lifecycleStateLabel, modelAvailabilityStateLabel } from '@/shared/lib/enumLabels'
import type { AIProvider } from '@/shared/types'
import {
  Badge,
  Button,
  ConfirmAction,
  Modal,
  Panel,
  SettingsList,
  SettingsListItem,
} from '@/shared/ui'
import type { AdminModelOption } from '../model/aiAdapter'
import { BINDING_PURPOSES, purposeLabel } from '../model/aiConfig'
import { useAiAdminMutations, useModelDetail } from './api'
import { PriceField } from './ModelFormSupport'
import { EMPTY_MODEL_FORM, formFromModel, pricingFromForm, type ModelForm } from './modelForm'
import { DataBoundary } from './common'
import { editorRecord, errorText } from './utils'
import { formatModelPricing } from './labels'

export function ModelsSection({
  models,
  providers,
}: Readonly<{
  models: AdminModelOption[]
  providers: AIProvider[]
}>) {
  const { t } = useTranslation()
  const { locale } = useApp()
  const mutations = useAiAdminMutations()
  const formId = useId()
  const [open, setOpen] = useState(false)
  const [editingId, setEditingId] = useState<string | null>(null)
  const [draft, setDraft] = useState<Partial<ModelForm>>({})
  const [error, setError] = useState('')
  const detail = useModelDetail(editingId)
  const { record, loading, unavailable } = editorRecord(editingId, detail)
  const form = {
    ...(record ? formFromModel(record) : EMPTY_MODEL_FORM),
    ...draft,
  }
  const saving = mutations.modelCreate.isPending || mutations.modelUpdate.isPending

  const close = () => {
    setOpen(false)
    setEditingId(null)
    setDraft({})
    setError('')
  }
  const edit = (model: AdminModelOption) => {
    setEditingId(model.id)
    setOpen(true)
  }
  const save = async (event: FormEvent) => {
    event.preventDefault()
    if (loading || unavailable || saving) return
    setError('')
    const common = {
      lifecycleState: form.lifecycleState,
      contextWindow: form.contextWindow ? Number(form.contextWindow) : null,
      maxOutputTokens: form.maxOutputTokens ? Number(form.maxOutputTokens) : null,
      allowedBindingPurposes: form.purposes,
      pricing: pricingFromForm(form),
    }
    try {
      if (editingId) await mutations.modelUpdate.mutateAsync({ id: editingId, body: common })
      else
        await mutations.modelCreate.mutateAsync({
          ...common,
          providerCatalogId: form.providerCatalogId,
          modelName: form.modelName.trim(),
        })
      toast.success(t('admin.aiPanel.messages.modelSaved'))
      close()
    } catch (saveError) {
      setError(errorText(saveError, t('admin.aiPanel.messages.modelSaveFailed'), t))
    }
  }
  const remove = async (model: AdminModelOption) => {
    try {
      await mutations.modelDelete.mutateAsync(model.id)
    } catch (deleteError) {
      toast.error(
        errorText(deleteError, t('admin.aiPanel.messages.modelDeleteFailed'), t, 'delete'),
      )
    }
  }

  return (
    <Panel className="settings-list-section">
      <div className="panel-heading">
        <div>
          <h2>{t('admin.aiPanel.metrics.visibleModels')}</h2>
          <p>{t('admin.aiPanel.notices.manualPricing')}</p>
        </div>
        <Button variant="default" onClick={() => setOpen(true)}>
          <Plus size={14} />
          {t('admin.aiPanel.actions.addModel')}
        </Button>
      </div>
      {models.length === 0 && (
        <div className="ai-empty">{t('admin.aiPanel.empty.noSelectableModels')}</div>
      )}
      <SettingsList label={t('admin.aiPanel.metrics.visibleModels')}>
        {models.map((model) => {
          const provider = providers.find((entry) => entry.id === model.providerCatalogId)
          return (
            <SettingsListItem
              key={model.id}
              title={model.modelName}
              description={provider?.displayName ?? model.providerCatalogId}
              summary={
                <>
                  <Badge tone={model.availabilityState === 'available' ? 'ready' : 'neutral'}>
                    {modelAvailabilityStateLabel(model.availabilityState, t)}
                  </Badge>
                  <span>
                    {t('admin.aiPanel.availableAccounts', {
                      accounts: model.availableAccountIds.length,
                    })}
                  </span>
                </>
              }
              actions={
                <Button
                  size="sm"
                  variant="ghost"
                  aria-label={`${t('admin.edit')}: ${model.modelName}`}
                  onClick={() => edit(model)}
                >
                  {t('common.edit')}
                </Button>
              }
            >
              <dl className="ai-record-facts">
                <div>
                  <dt>{t('admin.aiPanel.fields.purposes')}</dt>
                  <dd>
                    {model.allowedBindingPurposes
                      .map((purpose) => purposeLabel(purpose, t))
                      .join(' · ') || '—'}
                  </dd>
                </div>
                <div>
                  <dt>{t('admin.aiPanel.fields.pricing')}</dt>
                  <dd>{formatModelPricing(model.pricing, locale, t)}</dd>
                </div>
                <div>
                  <dt>{t('admin.aiPanel.fields.contextWindow')}</dt>
                  <dd>{model.contextWindow?.toLocaleString(locale) ?? '—'}</dd>
                </div>
              </dl>
              <ConfirmAction
                action={t('common.delete')}
                label={`${t('common.delete')}: ${model.modelName}`}
                description={t('admin.aiPanel.dialogs.deleteModelDescription', {
                  model: model.modelName,
                })}
                disabled={mutations.modelDelete.isPending}
                onConfirm={() => void remove(model)}
              />
            </SettingsListItem>
          )
        })}
      </SettingsList>
      <Modal
        open={open}
        onOpenChange={(next) => !next && close()}
        title={
          editingId
            ? t('admin.aiPanel.dialogs.editModelTitle')
            : t('admin.aiPanel.dialogs.addModelTitle')
        }
        description={t('admin.aiPanel.dialogs.modelDescription')}
        wide
        footer={
          <>
            <Button type="button" onClick={close}>
              {t('admin.cancel')}
            </Button>
            <Button
              variant="default"
              type="submit"
              form={formId}
              disabled={loading || unavailable || saving}
            >
              {t('admin.save')}
            </Button>
          </>
        }
      >
        <form id={formId} className="ai-form" onSubmit={(event) => void save(event)}>
          <DataBoundary
            loading={loading}
            error={unavailable}
            errorTitle={t('admin.aiPanel.messages.modelLoadFailed')}
            onRetry={() => void detail.refetch()}
          >
            <div className="field-grid">
              <Field label={t('admin.provider')} required>
                {(control) => (
                  <Select
                    {...control}
                    disabled={Boolean(editingId)}
                    value={form.providerCatalogId}
                    placeholder={t('admin.selectProvider')}
                    onValueChange={(value) => setDraft({ ...draft, providerCatalogId: value })}
                    options={providers.map((provider) => ({
                      value: provider.id,
                      label: provider.displayName,
                    }))}
                  />
                )}
              </Field>
              <TextField
                label={t('admin.model')}
                required
                disabled={Boolean(editingId)}
                value={form.modelName}
                onChange={(event) => setDraft({ ...draft, modelName: event.target.value })}
              />
              <Field label={t('admin.aiPanel.fields.lifecycle')}>
                {(control) => (
                  <Select
                    {...control}
                    value={form.lifecycleState}
                    onValueChange={(value) => setDraft({ ...draft, lifecycleState: value })}
                    options={(['active', 'preview', 'deprecated', 'disabled'] as const).map(
                      (state) => ({
                        value: state,
                        label: lifecycleStateLabel(state, t),
                      }),
                    )}
                  />
                )}
              </Field>
              <TextField
                label={t('admin.aiPanel.fields.contextWindow')}
                type="number"
                min="0"
                value={form.contextWindow}
                onChange={(event) => setDraft({ ...draft, contextWindow: event.target.value })}
              />
              <TextField
                label={t('admin.maxOutputTokens')}
                type="number"
                min="0"
                value={form.maxOutputTokens}
                onChange={(event) => setDraft({ ...draft, maxOutputTokens: event.target.value })}
              />
            </div>
            <label className="check-field">
              <Checkbox
                checked={form.pricingEnabled}
                onCheckedChange={(checked) =>
                  setDraft({ ...draft, pricingEnabled: checked === true })
                }
              />
              {t('admin.aiPanel.fields.pricing')}
            </label>
            {form.pricingEnabled && (
              <div className="field-grid">
                <TextField
                  label={t('admin.aiPanel.fields.currency')}
                  required
                  pattern="[a-zA-Z]{3}"
                  value={form.currency}
                  onChange={(event) => setDraft({ ...draft, currency: event.target.value })}
                />
                <PriceField
                  label={t('admin.aiPanel.fields.inputPricePer1m')}
                  value={form.input}
                  onChange={(input) => setDraft({ ...draft, input })}
                />
                <PriceField
                  label={t('admin.aiPanel.fields.cachedInputPricePer1m')}
                  required={false}
                  value={form.cachedInput}
                  onChange={(cachedInput) => setDraft({ ...draft, cachedInput })}
                />
                <PriceField
                  label={t('admin.aiPanel.fields.cacheWriteInputPricePer1m')}
                  required={false}
                  value={form.cacheWrite}
                  onChange={(cacheWrite) => setDraft({ ...draft, cacheWrite })}
                />
                <PriceField
                  label={t('admin.aiPanel.fields.outputPricePer1m')}
                  value={form.output}
                  onChange={(output) => setDraft({ ...draft, output })}
                />
              </div>
            )}
            <CheckboxGroup
              label={t('admin.aiPanel.fields.purposes')}
              value={form.purposes}
              options={BINDING_PURPOSES.map((value) => ({ value, label: purposeLabel(value, t) }))}
              onValueChange={(purposes) => setDraft({ ...draft, purposes })}
            />
            {form.pricingEnabled && (
              <label className="check-field">
                <Checkbox
                  checked={form.longEnabled}
                  onCheckedChange={(checked) =>
                    setDraft({ ...draft, longEnabled: checked === true })
                  }
                />
                {t('admin.aiPanel.fields.longContextPricing')}
              </label>
            )}
            {form.pricingEnabled && form.longEnabled && (
              <div className="field-grid ai-long-pricing">
                <TextField
                  label={t('admin.aiPanel.fields.longContextThresholdTokens')}
                  required
                  type="number"
                  min="1"
                  max="2147483647"
                  value={form.longThreshold}
                  onChange={(event) => setDraft({ ...draft, longThreshold: event.target.value })}
                />
                <PriceField
                  label={t('admin.aiPanel.fields.longContextInputPricePer1m')}
                  value={form.longInput}
                  onChange={(longInput) => setDraft({ ...draft, longInput })}
                />
                <PriceField
                  label={t('admin.aiPanel.fields.longContextCachedInputPricePer1m')}
                  value={form.longCachedInput}
                  onChange={(longCachedInput) => setDraft({ ...draft, longCachedInput })}
                />
                <PriceField
                  label={t('admin.aiPanel.fields.longContextOutputPricePer1m')}
                  value={form.longOutput}
                  onChange={(longOutput) => setDraft({ ...draft, longOutput })}
                />
              </div>
            )}
            {error && (
              <p className="ai-inline-error" role="alert">
                {error}
              </p>
            )}
          </DataBoundary>
        </form>
      </Modal>
    </Panel>
  )
}
