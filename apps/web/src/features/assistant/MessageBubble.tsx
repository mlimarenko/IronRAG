import { BookOpen, LoaderCircle, ShieldCheck } from 'lucide-react'
import { useEffect, useState } from 'react'
import type { ComponentProps } from 'react'
import { useTranslation } from 'react-i18next'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'

import { assistantFailureMessage } from '@/features/assistant/model/assistantFailure'
import { answerCitations } from './model/answerCitations'
import {
  isInProgressAssistantTurn,
  projectTurnElapsed,
} from '@/features/assistant/components/assistant-page/assistantPageState'
import {
  displayedVerificationState,
  VERIFICATION_TONE,
  verificationAdvice,
  verificationLabel,
} from '@/features/assistant/model/verificationConfig'
import { useApp } from '@/shared/contexts/app-context'
import { ActionGroup, Badge, Button, CopyButton } from '@/shared/ui'
import type { AssistantMessage } from '@/shared/types'

type MessageBubbleProps = Readonly<{
  isError?: boolean
  message: AssistantMessage
  sourceCount: number
  onClarify: (text: string) => void
  onSources: () => void
  onRetry?: (() => void) | undefined
  retryDisabled?: boolean | undefined
}>

function formatElapsed(ms: number, t: ReturnType<typeof useTranslation>['t']): string {
  const seconds = Math.max(0, Math.floor(ms / 1000))
  if (seconds < 60) return t('assistant.durationSeconds', { count: seconds })
  return t('assistant.durationMinutesSeconds', {
    minutes: Math.floor(seconds / 60),
    seconds: seconds % 60,
  })
}

function useServerAnchoredElapsed(
  reportedMs: number | undefined,
  stopwatchStartMs: number | undefined,
  live: boolean,
): number {
  const [initialStartMs] = useState(() => performance.now() - (reportedMs ?? 0))
  const [tickMs, setTickMs] = useState(() => performance.now())

  // Ticks start from the arrival of the latest server value, so the first
  // visible second after a late report is a full second, not the remains of a
  // tick window that began before the report existed.
  useEffect(() => {
    if (!live) return undefined
    const timer = window.setInterval(() => setTickMs(performance.now()), 1000)
    return () => window.clearInterval(timer)
  }, [live, stopwatchStartMs])

  return projectTurnElapsed(reportedMs, stopwatchStartMs ?? initialStartMs, tickMs)
}

// An answer cannot confirm any image source it quotes: a Wiki-relative path
// or an absolute URL both point at resources this app cannot vouch for, and
// loading them would issue a request for unconfirmed content. Show the caption
// text instead of an <img>, so nothing is fetched.
function MarkdownImage({ alt }: ComponentProps<'img'>) {
  return <>{alt ?? ''}</>
}

export function MessageBubble({
  isError = false,
  message,
  sourceCount,
  onClarify,
  onSources,
  onRetry,
  retryDisabled = false,
}: MessageBubbleProps) {
  const { t } = useTranslation()
  const { locale } = useApp()
  const isWorking = isInProgressAssistantTurn(message)
  const finishedEmpty = message.role === 'assistant' && !isWorking && !message.content.trim()
  const showAsError =
    isError ||
    message.outcomeUnconfirmed === true ||
    message.failureCode !== undefined ||
    finishedEmpty
  const pendingExpired = finishedEmpty && typeof message.elapsedMs === 'number'
  const emptyMessage =
    message.failureCode || pendingExpired
      ? t('assistant.serverFailure')
      : t('assistant.noResponseGenerated')
  const failureText = assistantFailureMessage(message.failureCode, t)
  const content = failureText ?? (message.content.trim() || (finishedEmpty ? emptyMessage : ''))
  const shownContent =
    message.role === 'assistant'
      ? answerCitations(content, message.evidence, t('assistant.citation'))
      : content
  const displayedElapsedMs = useServerAnchoredElapsed(
    message.elapsedMs,
    message.stopwatchStartMs,
    isWorking,
  )
  const activity = message.activityEvents?.at(-1)?.type
  const progressLabel = activity === 'persisting' ? t('assistant.saving') : t('assistant.working')
  const { evidence } = message
  const verificationState = displayedVerificationState(evidence)
  const outcome = evidence?.semanticVerification?.outcome
  const documentBound =
    verificationState === 'verified' &&
    outcome?.status === 'completed' &&
    outcome.assessment.units.some((unit) => unit.assertsDocumentAbsence)
  const hasAssessment = Boolean(evidence?.semanticVerification)
  const clarification = evidence?.clarification

  return (
    <article
      className={`message message--${message.role}${isWorking ? ' is-working' : ''}${showAsError ? ' is-error' : ''}`}
    >
      <div className="message-meta">
        <span>{message.role === 'assistant' ? t('assistant.title') : t('assistant.you')}</span>
        <time dateTime={message.timestamp}>
          {new Intl.DateTimeFormat(locale, {
            hour: '2-digit',
            minute: '2-digit',
          }).format(new Date(message.timestamp))}
        </time>
        {verificationState && (
          <Badge tone={VERIFICATION_TONE[verificationState]}>
            {documentBound ? t('assistant.documentBound') : verificationLabel(verificationState, t)}
          </Badge>
        )}
        {shownContent && !isWorking && !showAsError && (
          <CopyButton
            className="message-copy"
            value={shownContent}
            label={t('assistant.copyMessage')}
            iconOnly
          />
        )}
      </div>
      <div className="message-body">
        {shownContent && !showAsError && (
          <div className="message-text">
            <ReactMarkdown remarkPlugins={[remarkGfm]} components={{ img: MarkdownImage }}>
              {shownContent}
            </ReactMarkdown>
          </div>
        )}
        {shownContent && showAsError && (
          <div className="message-failure" role="alert">
            <p>{shownContent}</p>
            {onRetry && !message.outcomeUnconfirmed && !failureText && (
              <Button
                className="message-retry"
                size="sm"
                variant="outline"
                disabled={retryDisabled}
                onClick={onRetry}
              >
                {t('assistant.retryAction')}
              </Button>
            )}
          </div>
        )}
        {isWorking && (
          <div className="activity-feed">
            <div>
              <LoaderCircle className="spin" size={15} aria-hidden="true" />
              <output>{progressLabel}</output>
              <span aria-hidden="true">{formatElapsed(displayedElapsedMs, t)}</span>
            </div>
          </div>
        )}
        {evidence?.verificationWarnings.length ? (
          <div className="verification-warnings">
            <p>{verificationAdvice(evidence, t)}</p>
          </div>
        ) : null}
        {clarification?.required && (
          <div className="clarification">
            <strong>{clarification.question ?? t('assistant.clarification')}</strong>
            <ActionGroup>
              {clarification.answerCandidates.map((candidate) => (
                <Button
                  key={`${candidate.kind}-${candidate.label}`}
                  onClick={() => onClarify(candidate.label)}
                >
                  {candidate.label}
                </Button>
              ))}
            </ActionGroup>
          </div>
        )}
      </div>
      {message.role === 'assistant' && shownContent && !showAsError && (
        <footer className="message-actions">
          {(sourceCount > 0 || hasAssessment) && (
            <Button size="sm" variant="ghost" onClick={onSources}>
              {sourceCount > 0 ? (
                <BookOpen aria-hidden="true" />
              ) : (
                <ShieldCheck aria-hidden="true" />
              )}
              {sourceCount > 0
                ? t('assistant.showSources', { count: sourceCount })
                : t('assistant.showAssessment')}
            </Button>
          )}
          {message.durationMs !== undefined && (
            <span>
              {t('assistant.messageLatency', { duration: formatElapsed(message.durationMs, t) })}
            </span>
          )}
        </footer>
      )}
    </article>
  )
}
