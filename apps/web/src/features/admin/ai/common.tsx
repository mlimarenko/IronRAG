import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { Field, Select } from '@/components/ui'
import { useApp } from '@/shared/contexts/app-context'
import type { AIScopeKind } from '@/shared/types'
import { ErrorState, LoadingState } from '@/shared/ui'
import { aiScopeLabel } from './labels'

export function AiScopeField({
  value,
  onChange,
}: Readonly<{ value: AIScopeKind; onChange: (scope: AIScopeKind) => void }>) {
  const { t } = useTranslation()
  const { activeWorkspace, activeLibrary } = useApp()
  const options = (['instance', 'workspace', 'library'] as const).map((scope) => {
    const target =
      scope === 'workspace' ? activeWorkspace : scope === 'library' ? activeLibrary : null
    const label = aiScopeLabel(scope, t)
    return {
      value: scope,
      label: target ? `${label}: ${target.name}` : label,
      disabled: scope !== 'instance' && !target,
    }
  })
  return (
    <Field label={t('common.scope')}>
      {(control) => (
        <Select {...control} options={options} value={value} onValueChange={onChange} />
      )}
    </Field>
  )
}

export function DataBoundary({
  loading,
  error,
  errorTitle,
  onRetry,
  children,
}: Readonly<{
  loading: boolean
  error: unknown
  errorTitle?: string
  onRetry: () => void
  children: ReactNode
}>) {
  const { t } = useTranslation()
  if (loading) return <LoadingState />
  if (error) return <ErrorState title={errorTitle ?? t('common.error')} onRetry={onRetry} />
  return <>{children}</>
}
