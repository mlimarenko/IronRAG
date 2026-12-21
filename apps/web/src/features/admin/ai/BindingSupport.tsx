import { AlertTriangle, ArrowRight, CheckCircle2, CircleAlert } from 'lucide-react'
import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'

import { useApp } from '@/shared/contexts/app-context'
import { Tooltip } from '@/shared/Tooltip'
import { formatDate } from '@/shared/format'
import { modelAvailabilityStateLabel, validationStateLabel } from '@/shared/lib/enumLabels'
import type { AIAccount } from '@/shared/types'
import { Badge, Button, ErrorState, LoadingState } from '@/shared/ui'
import type { AdminModelOption } from '../model/aiAdapter'
import { bindingRequestTuning } from './bindingForm'
import type { BindingResolution } from '../model/aiConfig'
import { useAiAdminMutations, useBindingValidation, useBindingValidations } from './api'

export function ValidationHistory({ bindingId }: Readonly<{ bindingId: string }>) {
  const { t } = useTranslation()
  const { locale } = useApp()
  const { bindingValidate } = useAiAdminMutations()
  const history = useBindingValidations(bindingId)
  const attempts = history.data ?? []
  const activeId =
    bindingValidate.data?.id ??
    attempts.find((attempt) => attempt.validationState === 'pending')?.id ??
    null
  const active = useBindingValidation(bindingId, activeId)
  const latest = active.data
  const pending = activeId !== null && (!latest || latest.validationState === 'pending')
  const refetchHistory = history.refetch
  useEffect(() => {
    if (latest && latest.validationState !== 'pending') void refetchHistory()
  }, [latest, refetchHistory])
  const rows = latest
    ? [latest, ...attempts.filter((attempt) => attempt.id !== latest.id)]
    : attempts
  const retryValidationRead = () => {
    const target = history.isError ? history : active
    Promise.resolve(target.refetch()).catch(() => undefined)
  }
  return (
    <div className="validation-history">
      <div className="validation-history__heading">
        <strong>{t('admin.validationHistory')}</strong>
        <Button
          size="sm"
          type="button"
          onClick={() => bindingValidate.mutate(bindingId)}
          disabled={bindingValidate.isPending || pending || history.isPending || history.isError}
          aria-busy={bindingValidate.isPending}
        >
          {t('admin.validate')}
        </Button>
      </div>
      {bindingValidate.isError && (
        <p className="ai-inline-error" role="alert">
          {t('admin.aiPanel.validation.startFailed')}
        </p>
      )}
      {history.isError || active.isError ? (
        <ErrorState
          title={t('admin.aiPanel.validation.readFailed')}
          onRetry={retryValidationRead}
          retrying={history.isFetching || active.isFetching}
        />
      ) : history.isPending || (activeId && active.isPending) ? (
        <LoadingState />
      ) : rows.length === 0 ? (
        <p className="ai-empty">{t('admin.aiPanel.validation.empty')}</p>
      ) : (
        rows.map((attempt) => (
          <div className="aicfg-validation-entry" key={attempt.id}>
            {attempt.validationState === 'succeeded' ? (
              <CheckCircle2 size={15} />
            ) : (
              <CircleAlert size={15} />
            )}
            <div>
              <strong>
                {attempt.validationState === 'pending'
                  ? t('admin.aiPanel.validation.pending')
                  : validationStateLabel(attempt.validationState, t)}
              </strong>
              {attempt.failureCode && <code>{attempt.failureCode}</code>}
              {attempt.message && <span>{attempt.message}</span>}
            </div>
            <Tooltip content={formatDate(attempt.checkedAt, locale)}>
              <time dateTime={attempt.checkedAt}>
                {formatDate(attempt.checkedAt, locale, { dateStyle: 'short', timeStyle: 'short' })}
              </time>
            </Tooltip>
          </div>
        ))
      )}
    </div>
  )
}

export function BindingRoute({
  resolved,
  accounts,
  models,
  compact = false,
}: Readonly<{
  resolved: BindingResolution
  accounts: AIAccount[]
  models: AdminModelOption[]
  compact?: boolean
}>) {
  const { t } = useTranslation()
  const binding = resolved.effectiveBinding
  const account = accounts.find((entry) => entry.id === binding?.accountId)
  const model = models.find((entry) => entry.id === binding?.modelCatalogId)
  if (!binding || !account || !model) return null
  const unavailable = !model.availableAccountIds.includes(account.id)
  const tuning = bindingRequestTuning(binding.extraParams)
  if (compact) {
    return (
      <div className="binding-summary">
        <strong>{model.modelName}</strong>
        <span>{account.label}</span>
        {unavailable && (
          <Badge tone="warning">{modelAvailabilityStateLabel('unavailable', t)}</Badge>
        )}
      </div>
    )
  }
  return (
    <>
      <div className="binding-route">
        <div>
          <span>{t('admin.aiPanel.fields.account')}</span>
          <strong>{account.label}</strong>
        </div>
        <ArrowRight size={15} />
        <div>
          <span>{t('admin.model')}</span>
          <strong>{model.modelName}</strong>
        </div>
      </div>
      {(tuning.reasoningEffort || tuning.serviceTier) && (
        <p className="binding-tuning">
          {tuning.serviceTier && (
            <Badge tone="ready">
              {t(`admin.aiPanel.requestTuning.tier.${tuning.serviceTier}`, {
                defaultValue: tuning.serviceTier,
              })}
            </Badge>
          )}
          {tuning.reasoningEffort && (
            <Badge tone="neutral">
              {t('admin.aiPanel.requestTuning.reasoningBadge', {
                effort: t(`admin.aiPanel.requestTuning.reasoning.${tuning.reasoningEffort}`, {
                  defaultValue: tuning.reasoningEffort,
                }),
              })}
            </Badge>
          )}
        </p>
      )}
      {unavailable && (
        <p className="ai-warning">
          <AlertTriangle size={13} />
          {t('admin.aiPanel.messages.bindingModelUnavailable', { model: model.modelName })}
        </p>
      )}
    </>
  )
}
