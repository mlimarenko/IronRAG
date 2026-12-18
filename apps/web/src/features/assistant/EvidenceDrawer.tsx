import { ExternalLink, Network } from 'lucide-react'
import type { TFunction } from 'i18next'
import { useMemo, useRef, useState } from 'react'
import { Link } from 'react-router-dom'
import { useTranslation } from 'react-i18next'

import { useApp } from '@/shared/contexts/app-context'
import { humanizeToken, technicalFactKindLabel } from '@/shared/lib/enumLabels'
import { Button, Drawer, ScreenState } from '@/shared/ui'
import type { EvidenceBundle, SourceAccess } from '@/shared/types'
import { ExecutionTimeline } from './ExecutionTimeline'
import { SemanticVerificationDetails } from './SemanticVerificationDetails'

type EvidenceDrawerProps = Readonly<{
  evidence: EvidenceBundle | null
  open: boolean
  onOpenChange: (open: boolean) => void
}>

type EvidenceItem = {
  detail?: string
  entityType?: string
  id: string
  nodeId?: string
  rank: number | null
  score: number | null
  sectionPath?: string
  sourceAccess?: SourceAccess | null
  title: string
  type: 'chunk' | 'segment' | 'documentWindow' | 'fact' | 'entity' | 'relation'
  window?: EvidenceBundle['documentWindowRefs'][number]
}

const REFERENCES_PAGE_SIZE = 12

function evidenceItems(evidence: EvidenceBundle, t: TFunction): EvidenceItem[] {
  const segments = evidence.segmentRefs.map<EvidenceItem>((reference) => ({
    ...(reference.excerpt ? { detail: reference.excerpt } : {}),
    sourceAccess: reference.sourceAccess,
    id: `segment-${reference.segmentId}-${reference.segmentOrdinal}`,
    rank: reference.segmentOrdinal,
    score: reference.relevance,
    title: reference.documentTitle || reference.documentName,
    type: 'segment',
  }))
  const windows = evidence.documentWindowRefs.map<EvidenceItem>((reference) => ({
    detail: reference.excerpt,
    sourceAccess: reference.sourceAccess,
    id: `window-${reference.documentId}@${reference.revisionId}:${reference.sliceStartOffset}:${reference.sliceEndOffset}`,
    rank: reference.rank,
    score: null,
    title: reference.documentTitle,
    type: 'documentWindow',
    window: reference,
  }))
  const chunks = evidence.chunkRefs.map<EvidenceItem>((reference) => ({
    ...(reference.excerpt ? { detail: reference.excerpt } : {}),
    id: `chunk-${reference.chunkId}`,
    rank: reference.rank,
    score: reference.score,
    sourceAccess: reference.sourceAccess,
    ...(reference.sectionPath.length > 0 ? { sectionPath: reference.sectionPath.join(' / ') } : {}),
    title: reference.documentTitle ?? '',
    type: 'chunk',
  }))
  const facts = evidence.factRefs.map<EvidenceItem>((reference, index) => ({
    detail: technicalFactKindLabel(reference.factKind, t),
    id: `fact-${reference.factKind}-${reference.value}-${index}`,
    rank: index + 1,
    score: reference.confidence,
    title: reference.value,
    type: 'fact',
  }))
  const entities = evidence.entityRefs.map<EvidenceItem>((reference, index) => ({
    entityType: reference.type,
    id: `entity-${reference.entityId}`,
    nodeId: reference.entityId,
    rank: index + 1,
    score: reference.relevance,
    title: reference.label,
    type: 'entity',
  }))
  const relations = evidence.relationRefs.map<EvidenceItem>((reference, index) => ({
    detail:
      reference.sourceLabel === reference.relation
        ? reference.targetLabel
        : `${reference.sourceLabel} → ${reference.targetLabel}`,
    id: `relation-${reference.relation}-${index}`,
    rank: index + 1,
    score: reference.weight,
    title: humanizeToken(reference.relation),
    type: 'relation',
  }))
  return [...windows, ...segments, ...chunks, ...facts, ...entities, ...relations]
}

export function EvidenceDrawer({ evidence: view, open, onOpenChange }: EvidenceDrawerProps) {
  const { t } = useTranslation()
  const items = useMemo(() => (view ? evidenceItems(view, t) : []), [t, view])
  const total = Math.max(view?.referenceSummary?.totalCount ?? 0, items.length)
  const reportOnly = items.length === 0 && Boolean(view?.semanticVerification)
  const title = reportOnly ? t('assistant.semantic.title') : `${t('assistant.sources')} · ${total}`

  return (
    <Drawer open={open} onOpenChange={onOpenChange} title={title}>
      {view?.semanticVerification ? (
        <SemanticVerificationDetails
          report={view.semanticVerification}
          sourceReferences={[...view.segmentRefs, ...view.documentWindowRefs, ...view.chunkRefs]}
          showTitle={!reportOnly}
        />
      ) : null}
      {!reportOnly && (
        <ScreenState
          scenario={items.length === 0 ? 'empty' : 'ready'}
          emptyText={t('common.empty')}
          emptyHint={t('assistant.noEvidenceDesc')}
        >
          <EvidenceList items={items} total={total} />
        </ScreenState>
      )}
      {view?.runtimeStageSummaries?.length ? (
        <details className="evidence-timeline">
          <summary>{t('assistant.timeline')}</summary>
          <ExecutionTimeline stages={view.runtimeStageSummaries} />
        </details>
      ) : null}
    </Drawer>
  )
}

function EvidenceList({ items, total }: Readonly<{ items: EvidenceItem[]; total: number }>) {
  const { t } = useTranslation()
  const { locale } = useApp()
  const percent = useMemo(() => new Intl.NumberFormat(locale, { style: 'percent' }), [locale])
  const [visibleCount, setVisibleCount] = useState(REFERENCES_PAGE_SIZE)
  const firstAdded = useRef<number | null>(null)
  const visibleItems = items.slice(0, visibleCount)
  const counts = new Map<EvidenceItem['type'], number>()
  for (const { type } of items) counts.set(type, (counts.get(type) ?? 0) + 1)
  return (
    <>
      {counts.size > 1 && (
        <dl className="evidence-summary">
          {Array.from(counts, ([type, count]) => (
            <div key={type}>
              <dt>{t(`assistant.evidenceTypes.${type}`)}</dt>
              <dd>{count}</dd>
            </div>
          ))}
        </dl>
      )}
      <div className="evidence-list">
        {visibleItems.map((item, index) => (
          <article
            key={item.id}
            tabIndex={-1}
            ref={(node) => {
              if (node && firstAdded.current === index) {
                firstAdded.current = null
                node.focus()
              }
            }}
          >
            <div className="evidence-meta">
              <span>
                {t(`assistant.evidenceTypes.${item.type}`)}{' '}
                {item.rank != null && item.rank > 0 && item.rank}
              </span>
              {/* Raw ranking scores outside the unit interval are not percentages. */}
              {item.score != null && item.score >= 0 && item.score <= 1 && (
                <span>{percent.format(item.score)}</span>
              )}
            </div>
            {item.title && <strong>{item.title}</strong>}
            {item.sectionPath && <p className="evidence-path">{item.sectionPath}</p>}
            {item.detail && (item.type !== 'segment' || item.detail !== item.title) && (
              <p className={item.window ? 'evidence-exact-text' : undefined}>{item.detail}</p>
            )}
            {item.window && (
              <p className="evidence-path">
                {t('assistant.sourceCharacterRange', {
                  start: item.window.sliceStartOffset,
                  end: item.window.sliceEndOffset,
                })}
                <bdi>{`${item.window.documentId}@${item.window.revisionId}`}</bdi>
              </p>
            )}
            {item.entityType && (
              <p>
                {t(`graph.nodeTypes.${item.entityType}`, {
                  defaultValue: humanizeToken(item.entityType),
                })}
              </p>
            )}
            {item.nodeId && (
              <Button asChild size="sm" variant="link">
                <Link to={`/graph?${new URLSearchParams({ nodeId: item.nodeId })}`}>
                  <Network aria-hidden="true" />
                  {t('assistant.openGraph')}
                </Link>
              </Button>
            )}
            {item.sourceAccess && (
              <Button asChild size="sm" variant="link">
                <a
                  href={item.sourceAccess.href}
                  target={item.sourceAccess.kind === 'external_url' ? '_blank' : undefined}
                  rel={item.sourceAccess.kind === 'external_url' ? 'noreferrer' : undefined}
                >
                  <ExternalLink aria-hidden="true" />
                  {item.sourceAccess.kind === 'stored_document'
                    ? t('assistant.openSourceDocument')
                    : t('assistant.openSourceLink')}
                </a>
              </Button>
            )}
          </article>
        ))}
      </div>
      {visibleCount < items.length && (
        <Button
          className="evidence-show-more"
          variant="ghost"
          onClick={() => {
            firstAdded.current = visibleCount
            setVisibleCount(visibleCount + REFERENCES_PAGE_SIZE)
          }}
        >
          {t('assistant.showMore')}
        </Button>
      )}
      {visibleItems.length < total && (
        <output className="evidence-truncated">
          {t('assistant.sourcesShown', {
            shown: visibleItems.length,
            total,
          })}
        </output>
      )}
    </>
  )
}
