import { Field, Textarea } from '@/components/ui'
import { useTranslation } from 'react-i18next'

type Props = {
  value: string
  onChange: (value: string) => void
  autoFocus?: boolean
  disabled?: boolean
  error?: string | null
}

export function DocumentHintField({
  value,
  onChange,
  autoFocus,
  disabled,
  error,
}: Readonly<Props>) {
  const { t } = useTranslation()
  return (
    <Field
      className="document-hint-field"
      label={t('documents.documentHint')}
      description={t('documents.documentHintHelp')}
      error={error ? <span role="alert">{error}</span> : undefined}
    >
      {(control) => (
        <Textarea
          {...control}
          autoFocus={autoFocus}
          disabled={disabled}
          maxLength={1024}
          value={value}
          onChange={(event) => onChange(event.target.value)}
          placeholder={t('documents.documentHintEditPlaceholder')}
        />
      )}
    </Field>
  )
}
