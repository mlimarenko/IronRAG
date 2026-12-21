import type { TFunction } from 'i18next'
import type { EvidenceBundle, VerificationState } from '@/shared/types'

export function verificationAdvice(evidence: EvidenceBundle, t: TFunction): string {
  const codes = evidence.verificationWarnings
  if (evidence.verificationState === 'conflicting' || codes.includes('semantic_contradiction'))
    return t('assistant.checkConflict')
  if (evidence.verificationState === 'failed' || codes.includes('semantic_operational_failure'))
    return t('assistant.checkFailed')
  if (codes.includes('semantic_completeness_undetermined')) return t('assistant.checkCompleteness')
  return t('assistant.checkEvidence')
}

export function displayedVerificationState(
  evidence: EvidenceBundle | undefined,
): VerificationState | undefined {
  if (
    evidence?.verificationState === 'verified' &&
    evidence.answerDisposition !== 'factual_ready'
  ) {
    return undefined
  }
  return evidence?.verificationState
}

export const VERIFICATION_TONE: Record<VerificationState, string> = {
  verified: 'verified',
  partially_supported: 'partially_supported',
  conflicting: 'conflicting',
  insufficient_evidence: 'sparse',
  failed: 'failed',
  not_run: 'neutral',
}

export function verificationLabel(state: VerificationState, t: TFunction): string {
  switch (state) {
    case 'verified':
      return t('assistant.verified')
    case 'partially_supported':
      return t('assistant.partiallySupported')
    case 'conflicting':
      return t('assistant.conflictingEvidence')
    case 'insufficient_evidence':
      return t('assistant.insufficientEvidence')
    case 'failed':
      return t('assistant.verificationFailed')
    case 'not_run':
      return t('assistant.verificationNotRun')
  }
}
