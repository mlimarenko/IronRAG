import { useId } from 'react'
import { useTranslation } from 'react-i18next'
import type {
  SemanticEvidenceLink,
  SemanticMissingCaveat,
  SemanticVerificationReport,
} from '@/shared/api/generated'
import type { EvidenceBundle } from '@/shared/types'
import { Badge, Button } from '@/shared/ui'
import { downloadSourceRevision, hasSourceRevision } from './sourceRevision'

type QuoteSource = Pick<
  EvidenceBundle['chunkRefs'][number],
  'documentId' | 'revisionId' | 'sourceAccess'
>

type ReportProps = Readonly<{
  report: SemanticVerificationReport
  sourceReferences: readonly QuoteSource[]
}>

type DetailsProps = ReportProps & Readonly<{ showTitle?: boolean }>

// The API bounds each caveat's own evidence but not the caveat list, so two
// caveats may share a description or an entire payload. The identity covers
// the payload and repeats are told apart by occurrence, not by position.
function keyedCaveats(caveats: readonly SemanticMissingCaveat[]) {
  const seen = new Map<string, number>()
  return caveats.map((caveat) => {
    const identity = JSON.stringify([
      caveat.description,
      caveat.evidence.map((link) => [link.sourceId, link.span.start, link.span.end]),
    ])
    const occurrence = seen.get(identity) ?? 0
    seen.set(identity, occurrence + 1)
    return { caveat, key: occurrence === 0 ? identity : `${identity}#${occurrence}` }
  })
}

function SourceQuotes({
  evidence,
  report,
  sourceReferences,
}: ReportProps & Readonly<{ evidence: SemanticEvidenceLink[] }>) {
  const { t } = useTranslation()
  if (evidence.length === 0) return null
  return (
    <ul className="semantic-quotes">
      {evidence.map((link) => {
        const source = report.sources.find((entry) => entry.sourceId === link.sourceId)
        const hasStoredRevision =
          source &&
          typeof source.documentId === 'string' &&
          typeof source.documentRevisionId === 'string' &&
          hasSourceRevision(source.documentId, source.documentRevisionId) &&
          sourceReferences.some(
            (reference) =>
              reference.documentId === source.documentId &&
              reference.revisionId === source.documentRevisionId &&
              reference.sourceAccess?.kind === 'stored_document',
          )
        return (
          <li key={`${link.sourceId}:${link.span.start}:${link.span.end}`}>
            <blockquote
              className="semantic-exact-text"
              aria-label={t('assistant.semantic.sourceQuote')}
            >
              {link.quote}
            </blockquote>
            {source ? (
              <>
                <Badge>{t(`assistant.semantic.scope.${source.scope}`)}</Badge>
                {hasStoredRevision ? (
                  <Button
                    type="button"
                    variant="ghost"
                    onClick={() =>
                      void downloadSourceRevision(
                        source.documentId,
                        source.documentRevisionId,
                        t('documents.revisionDownloadFailed'),
                      )
                    }
                  >
                    {t('assistant.semantic.downloadRevision')}
                  </Button>
                ) : null}
              </>
            ) : null}
          </li>
        )
      })}
    </ul>
  )
}

export function SemanticVerificationDetails({
  report,
  sourceReferences,
  showTitle = true,
}: DetailsProps) {
  const { t, i18n } = useTranslation()
  const headingId = useId()
  const { outcome } = report
  const differentCandidate =
    report.visibleAnswerSha256 != null && report.visibleAnswerSha256 !== report.checkedAnswerSha256
  const assessment = outcome.status === 'completed' ? outcome.assessment : null
  const caveats = keyedCaveats(assessment?.missingCaveats ?? [])
  const occurrenceClaims = assessment?.units.flatMap((unit) => unit.wordCountClaims ?? []) ?? []
  const documentClaims =
    assessment?.units.flatMap((unit) => unit.wordDocumentCountClaims ?? []) ?? []
  const counts = (report.wordCounts ?? []).filter(
    (count) =>
      occurrenceClaims.some((claim) => claim.evidenceId === count.evidenceId) ||
      documentClaims.some((claim) => claim.evidenceId === count.evidenceId),
  )
  const numbers = new Intl.NumberFormat(i18n.resolvedLanguage)

  return (
    <section className="semantic-verification" aria-labelledby={showTitle ? headingId : undefined}>
      {showTitle ? <h3 id={headingId}>{t('assistant.semantic.title')}</h3> : null}
      <p className="semantic-context">
        {t(`assistant.semantic.${differentCandidate ? 'checkedCandidate' : 'checkedAnswer'}`)}
      </p>
      <Badge>{t(`assistant.semantic.status.${outcome.status}`)}</Badge>
      {outcome.status === 'failed' ? (
        <p>{t(`assistant.semantic.failure.${outcome.code}`)}</p>
      ) : null}
      {outcome.status === 'not_run' ? (
        <p>{t(`assistant.semantic.notRun.${outcome.reason}`)}</p>
      ) : null}
      {assessment ? (
        <>
          <dl className="semantic-assessment">
            <div>
              <dt>{t('assistant.semantic.claimSupport')}</dt>
              <dd>
                <Badge>{t(`assistant.semantic.support.${assessment.claimSupport}`)}</Badge>
              </dd>
            </div>
            <div>
              <dt>{t('assistant.semantic.completeness')}</dt>
              <dd>{t(`assistant.semantic.complete.${assessment.completeness}`)}</dd>
            </div>
            <div>
              <dt>{t('assistant.semantic.responseClassification')}</dt>
              <dd>{t(`assistant.semantic.response.${assessment.responseClassification}`)}</dd>
            </div>
          </dl>
          {counts.length > 0 ? (
            <div className="semantic-caveats">
              <h4>{t('assistant.semantic.wordCount.title')}</h4>
              <dl className="semantic-assessment">
                {counts.map((count) => {
                  const usedRows = new Set(
                    occurrenceClaims
                      .filter((claim) => claim.evidenceId === count.evidenceId)
                      .map((claim) => claim.documentIndex),
                  )
                  const documents = count.documents.filter((_, index) => usedRows.has(index))
                  return (
                    <div key={count.evidenceId}>
                      <dt>
                        <bdi>{count.word}</bdi>
                      </dt>
                      <dd>
                        {t('assistant.semantic.wordCount.occurrences', {
                          value: numbers.format(count.total),
                        })}
                      </dd>
                      {count.matchingDocuments != null ? (
                        <dd>
                          {t('assistant.semantic.wordCount.matchingDocuments', {
                            value: numbers.format(count.matchingDocuments),
                          })}
                        </dd>
                      ) : null}
                      <dd>
                        {t(
                          `assistant.semantic.wordCount.${count.documentGrantsOnly ? 'restricted' : 'library'}`,
                          {
                            library: count.library,
                            documents: numbers.format(count.countableDocuments),
                          },
                        )}
                      </dd>
                      {documents.length > 0 ? (
                        <dd>
                          <ul className="semantic-quotes">
                            {documents.map((document) => (
                              <li key={document.documentId}>
                                {t('assistant.semantic.wordCount.contribution', {
                                  document: document.documentTitle ?? document.documentId,
                                  value: numbers.format(document.count),
                                })}
                              </li>
                            ))}
                          </ul>
                        </dd>
                      ) : null}
                      {count.evidenceTruncated ? (
                        <dd>{t('assistant.semantic.wordCount.truncated')}</dd>
                      ) : null}
                    </div>
                  )
                })}
              </dl>
            </div>
          ) : null}
          {caveats.length > 0 ? (
            <div className="semantic-caveats">
              <h4>{t('assistant.semantic.missingCaveats')}</h4>
              {caveats.map(({ caveat, key }) => (
                <article key={key}>
                  <p className="semantic-exact-text">{caveat.description}</p>
                  <SourceQuotes
                    evidence={caveat.evidence}
                    report={report}
                    sourceReferences={sourceReferences}
                  />
                </article>
              ))}
            </div>
          ) : null}
        </>
      ) : null}
      {report.answerUnits.length > 0 ? (
        <div className="semantic-units">
          <h4>{t('assistant.semantic.answerBlocks')}</h4>
          {report.answerUnits.map((unit, index) => {
            const verdict = assessment?.units.find((entry) => entry.unitId === unit.unitId)
            return (
              <details key={unit.unitId} open>
                <summary>
                  {t('assistant.semantic.block', { number: index + 1 })}
                  {verdict ? (
                    <Badge>{t(`assistant.semantic.support.${verdict.support}`)}</Badge>
                  ) : null}
                </summary>
                <p className="semantic-exact-text" aria-label={t('assistant.semantic.checkedText')}>
                  {unit.text}
                </p>
                {verdict?.assertsDocumentAbsence ? (
                  <p>{t('assistant.semantic.assertsAbsence')}</p>
                ) : null}
                {verdict ? (
                  <SourceQuotes
                    evidence={verdict.evidence}
                    report={report}
                    sourceReferences={sourceReferences}
                  />
                ) : null}
              </details>
            )
          })}
        </div>
      ) : null}
    </section>
  )
}
