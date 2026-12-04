import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'

import { ErrorState, LoadingState } from '@/shared/ui'

export function DataBoundary({
  loading,
  error,
  onRetry,
  children,
}: Readonly<{
  loading: boolean
  error: unknown
  onRetry: () => void
  children: ReactNode
}>) {
  const { t } = useTranslation()
  if (loading) return <LoadingState />
  if (error) return <ErrorState title={t('common.error')} onRetry={onRetry} />
  return <>{children}</>
}
