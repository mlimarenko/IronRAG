import { useTranslation } from 'react-i18next'
import { Field, Textarea } from '@/components/ui'
import type { RuleField, WebRuleValues } from './lib/webIngestPatterns'

export function WebIngestRuleFields({
  groups,
  values,
  error,
  onChange,
}: Readonly<{
  groups: readonly ('crawl' | 'materialization')[]
  values: WebRuleValues
  error: (field: RuleField) => string | undefined
  onChange: (patch: Partial<WebRuleValues>) => void
}>) {
  const { t } = useTranslation()
  return (
    <>
      <p className="web-filter-hint">{t('documents.filterPatternsHelp')}</p>
      {groups.map((group) => (
        <fieldset key={group} className="web-filter-editor">
          <legend>{t(`documents.${group}FilterTitle`)}</legend>
          {(['Allow', 'Block'] as const).map((kind) => {
            const field = `${group}${kind}` as const
            return (
              <Field key={field} label={t(`documents.filter${kind}Patterns`)} error={error(field)}>
                {(control) => (
                  <Textarea
                    {...control}
                    rows={3}
                    spellCheck={false}
                    value={values[field]}
                    onChange={(event) => onChange({ [field]: event.target.value })}
                  />
                )}
              </Field>
            )
          })}
        </fieldset>
      ))}
    </>
  )
}
