import { Field, Select, TextField } from '@/components/ui'
import { useQuery } from '@tanstack/react-query'
import { ChevronRight } from 'lucide-react'
import { useId, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'
import type { TFunction } from 'i18next'

import type { WebIngestPolicy, WebIngestUrlFilter } from '@/shared/api/generated'
import { Badge, Button, ErrorState, LoadingState, Modal } from '@/shared/ui'
import { WebIngestRuleFields } from '@/shared/WebIngestRuleFields'
import { useFormErrors } from '@/shared/hooks/useFormErrors'
import { isSubdomainBoundaryAvailableForSeed } from '../../model/webIngestBoundary'
import {
  initialWebIngestForm,
  validateWebIngestForm,
  WEB_INGEST_LIMITS,
  webRulesChanged,
  type WebIngestFormError,
  type WebIngestFormValues,
} from '../../model/webIngestForm'
import { formatWebIngestPattern, PatternError } from '@/shared/lib/webIngestPatterns'
import { evaluateWebIngestUrlFilter } from '../../model/webIngestPreview'
import type { WebIngestController } from './useWebIngestController'

export function WebIngestDialog({ controller }: Readonly<{ controller: WebIngestController }>) {
  const { t } = useTranslation()
  const formId = useId()
  const { closeDialog, webIngestLoading } = controller
  const library = useQuery({
    ...controller.libraryOptions,
    refetchOnMount: 'always',
    refetchOnWindowFocus: false,
  })
  const policy =
    library.isSuccess && library.isFetchedAfterMount ? library.data.webIngestPolicy : null
  return (
    <Modal
      open
      onOpenChange={(open) => {
        if (!open) closeDialog()
      }}
      wide
      title={t('documents.addLink')}
      footer={
        <>
          <Button onClick={closeDialog}>
            {webIngestLoading ? t('common.close') : t('common.cancel')}
          </Button>
          {library.isError ? (
            <Button
              variant="default"
              disabled={library.isFetching}
              onClick={() => void library.refetch()}
            >
              {t('common.tryAgain')}
            </Button>
          ) : (
            <Button
              variant="default"
              type="submit"
              form={formId}
              disabled={!policy || webIngestLoading}
            >
              {webIngestLoading ? t('documents.starting') : t('documents.startIngest')}
            </Button>
          )}
        </>
      }
    >
      {policy ? (
        <WebIngestForm controller={controller} policy={policy} id={formId} />
      ) : library.isError ? (
        <ErrorState title={t('documents.webIngestPolicyLoadFailed')} />
      ) : (
        <LoadingState />
      )}
    </Modal>
  )
}

function fieldError(error: WebIngestFormError | undefined, t: TFunction) {
  if (!error) return undefined
  if (error instanceof PatternError)
    return t(`documents.patternError.${error.code}`, { line: error.line })
  if (error.code === 'webLimitRange')
    return t('documents.webLimitRange', { min: error.min, max: error.max })
  return t(`documents.${error.code}`)
}

function WebIngestForm({
  controller,
  policy,
  id,
}: Readonly<{
  controller: WebIngestController
  policy: WebIngestPolicy
  id: string
}>) {
  const { t } = useTranslation()
  const [values, setValues] = useState(() => initialWebIngestForm(policy, controller.initialRun))
  const [testUrl, setTestUrl] = useState('')
  const { form, showErrors, reportErrors } = useFormErrors()
  const recursive = values.mode === 'recursive_crawl'
  const { errors, rules, request, boundaryPolicy } = useMemo(
    () => validateWebIngestForm(values, policy),
    [values, policy],
  )
  function update(patch: Partial<WebIngestFormValues>) {
    setValues((current) => ({ ...current, ...patch }))
  }
  function error(field: keyof WebIngestFormValues) {
    return showErrors || (testUrl.trim() && errors[field] instanceof PatternError)
      ? fieldError(errors[field], t)
      : undefined
  }

  const ruleGroups = recursive
    ? (['crawl', 'materialization'] as const)
    : (['materialization'] as const)
  const summary = ruleGroups.flatMap((group) => {
    const filter = rules?.[`${group}Filter`]
    if (!filter || (!filter.allowPatterns.length && !filter.blockPatterns.length)) return []
    return t(`documents.${group}RuleCounts`, {
      allow: filter.allowPatterns.length,
      block: filter.blockPatterns.length,
    })
  })
  return (
    <form
      id={id}
      ref={form}
      noValidate
      className="web-ingest-form"
      onSubmit={(event) => {
        event.preventDefault()
        if (controller.webIngestLoading) return
        if (!request) reportErrors()
        else controller.startWebIngest({ request, policy })
      }}
    >
      <TextField
        fieldClassName="web-ingest-field--wide"
        label={t('documents.seedUrl')}
        description={t('documents.seedUrlHelp')}
        error={error('seedUrl')}
        type="url"
        autoFocus
        required
        autoComplete="url"
        spellCheck={false}
        value={values.seedUrl}
        onChange={(event) => update({ seedUrl: event.target.value })}
        placeholder={t('documents.seedUrlPlaceholder')}
      />
      <Field className={recursive ? '' : 'web-ingest-field--wide'} label={t('documents.mode')}>
        {(control) => (
          <Select<WebIngestFormValues['mode']>
            {...control}
            value={values.mode}
            options={[
              { value: 'single_page', label: t('documents.singlePage') },
              { value: 'recursive_crawl', label: t('documents.recursiveCrawl') },
            ]}
            onValueChange={(mode) => update({ mode })}
          />
        )}
      </Field>
      {recursive && (
        <>
          <Field label={t('documents.boundary')}>
            {(control) => (
              <Select<WebIngestFormValues['boundaryPolicy']>
                {...control}
                value={boundaryPolicy}
                options={[
                  { value: 'same_host', label: t('documents.sameHost') },
                  {
                    value: 'same_host_and_subdomains',
                    label: t('documents.sameHostAndSubdomains'),
                    disabled: !isSubdomainBoundaryAvailableForSeed(values.seedUrl),
                  },
                  { value: 'allow_external', label: t('documents.allowExternal') },
                ]}
                onValueChange={(boundaryPolicy) => update({ boundaryPolicy })}
              />
            )}
          </Field>
          {(['maxDepth', 'maxPages'] as const).map((field) => (
            <TextField
              key={field}
              label={t(`documents.${field}`)}
              description={t(`documents.${field}Help`)}
              error={error(field)}
              required
              type="number"
              {...WEB_INGEST_LIMITS[field]}
              value={values[field]}
              onChange={(event) => update({ [field]: event.target.value })}
            />
          ))}
        </>
      )}
      <details className="web-ingest-rules">
        <summary className="web-ingest-rules__summary">
          <ChevronRight className="web-ingest-rules__chevron" size={16} aria-hidden="true" />
          <span>{t('documents.webRulesTitle')}</span>
          <span className="web-ingest-rules__facts">
            {rules
              ? summary.join(' ') || t('documents.webRulesNone')
              : t('documents.webRulesInvalid')}
          </span>
        </summary>
        <div className="web-ingest-rules__body">
          <WebIngestRuleFields
            groups={ruleGroups}
            values={values}
            error={error}
            onChange={update}
          />
          <TextField
            label={t('documents.ruleTesterTitle')}
            description={t('documents.ruleTesterHint')}
            type="url"
            spellCheck={false}
            value={testUrl}
            onChange={(event) => setTestUrl(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') event.preventDefault()
            }}
            placeholder={t('documents.seedUrlPlaceholder')}
          />
          {rules && testUrl.trim() && (
            <div className="rule-tester__results" aria-live="polite">
              {ruleGroups.map((group) => (
                <RuleResult
                  key={group}
                  title={t(`documents.${group}FilterTitle`)}
                  url={testUrl}
                  filter={rules[`${group}Filter`]}
                />
              ))}
            </div>
          )}
        </div>
      </details>
      <p
        className="web-ingest-field--wide web-ingest-rules__note"
        data-changed={!!rules && webRulesChanged(policy, rules)}
        role="status"
      >
        {t('documents.webRulesDescription')}
      </p>
    </form>
  )
}

function RuleResult({
  url,
  filter,
  title,
}: Readonly<{ url: string; filter: WebIngestUrlFilter; title: string }>) {
  const { t } = useTranslation()
  const result = evaluateWebIngestUrlFilter(url, filter)
  const labels = {
    invalid_url: t('documents.ruleTesterInvalidBadge'),
    no_allow_match: t('documents.ruleTesterNoAllowBadge'),
    allowed_without_rules: t('documents.ruleTesterPass'),
    allowed: t('documents.ruleTesterPass'),
    blocked: t('documents.ruleTesterFail'),
  }
  return (
    <div className="rule-result">
      <span>
        <strong>{title}</strong>
        {result.matchedPattern && <small>{formatWebIngestPattern(result.matchedPattern)}</small>}
      </span>
      <Badge tone={result.passes ? 'ready' : 'failed'}>{labels[result.status]}</Badge>
    </div>
  )
}
