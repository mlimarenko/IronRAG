import { z } from 'zod'

import type { AssistantExecutionDetail } from './generated'
import { ResponseContractError } from './runtime'

const text = z.string()
const optionalText = text.nullish()
const number = z.number()
const optionalNumber = number.nullish()
const path = z.array(text)
const timestamp = text.refine((value) => Number.isFinite(Date.parse(value)))
const sourceAccess = z.object({ kind: text, href: text }).nullish()

const documentWindow = z
  .object({
    executionId: z.uuid(),
    documentId: z.uuid(),
    revisionId: z.uuid(),
    documentTitle: text,
    sliceStartOffset: z.int().nonnegative(),
    sliceEndOffset: z.int().positive(),
    excerpt: text,
    rank: z.int().positive(),
    sourceAccess,
  })
  .refine(
    ({ excerpt, sliceStartOffset, sliceEndOffset }) =>
      sliceEndOffset > sliceStartOffset &&
      Array.from(excerpt).length === sliceEndOffset - sliceStartOffset,
  )

const turn = z
  .object({
    id: text,
    conversationId: text,
    turnKind: text,
    contentText: text,
    createdAt: timestamp.nullish(),
    executionId: optionalText,
  })
  .nullish()

const quotes = z.array(
  z.object({
    sourceId: text,
    span: z.object({ start: number, end: number }),
    quote: text,
  }),
)

const semanticReport = z
  .object({
    answerUnits: z.array(z.object({ unitId: text, text })),
    sources: z.array(z.object({ sourceId: text, documentId: text, scope: text })),
    outcome: z.discriminatedUnion('status', [
      z.object({
        status: z.literal('completed'),
        assessment: z.object({
          claimSupport: text,
          completeness: text,
          responseClassification: text,
          missingCaveats: z.array(z.object({ description: text, evidence: quotes })),
          units: z.array(z.object({ unitId: text, support: text, evidence: quotes })),
        }),
      }),
      z.object({ status: z.literal('failed'), code: text }),
      z.object({ status: z.literal('not_run'), reason: text }),
    ]),
  })
  .nullish()

// Check the fields consumed by the answer and evidence UI, without re-projecting
// or discarding anything from the generated wire type.
const executionDetail = z.object({
  execution: z.object({
    id: text,
    conversationId: text,
    lifecycleState: text,
    failureCode: optionalText,
    requestTurnId: optionalText,
    responseTurnId: optionalText,
  }),
  requestTurn: turn,
  responseTurn: turn,
  runtimeSummary: z.object({ acceptedAt: timestamp, completedAt: timestamp.nullish() }),
  runtimeStageSummaries: z.array(z.object({ stageKind: text, durationMs: optionalNumber })),
  verificationState: text,
  verificationWarnings: z.array(z.object({ code: text, message: text })),
  semanticVerification: semanticReport,
  referenceSummary: z
    .object({ totalCount: number, returnedCount: number, truncated: z.boolean() })
    .nullish(),
  answerDisposition: text.optional(),
  clarification: z
    .object({
      required: z.boolean(),
      question: optionalText,
      answerCandidates: z
        .array(
          z.object({
            label: text,
            kind: text,
            confidence: optionalNumber,
            provenance: z.object({
              entityId: optionalText,
              documentId: optionalText,
              chunkId: optionalText,
            }),
          }),
        )
        .optional(),
    })
    .optional(),
  chunkReferences: z.array(
    z
      .object({
        chunkId: text,
        executionId: text,
        rank: number.nullable(),
        score: number.nullable(),
        sectionPath: path.nullish(),
        documentId: optionalText,
        revisionId: optionalText,
        documentTitle: optionalText,
        excerpt: optionalText,
        sourceAccess,
      })
      .refine(({ rank, score }) => (rank === null) === (score === null)),
  ),
  preparedSegmentReferences: z.array(
    z.object({
      segmentId: text,
      blockKind: text,
      sectionPath: path,
      headingTrail: path,
      rank: number,
      score: number,
      documentId: optionalText,
      documentTitle: optionalText,
      sourceAccess,
    }),
  ),
  documentWindowReferences: z.array(documentWindow),
  technicalFactReferences: z.array(
    z.object({ factKind: text, displayValue: text, canonicalValue: text, score: number }),
  ),
  entityReferences: z.array(
    z.object({ nodeId: text, label: text, entityType: optionalText, score: number }),
  ),
  relationReferences: z.array(
    z.object({ predicate: text, normalizedAssertion: optionalText, score: number }),
  ),
})

export function readExecutionDetail(value: unknown): AssistantExecutionDetail {
  if (!executionDetail.safeParse(value).success) {
    throw new ResponseContractError('Invalid assistant execution detail')
  }
  return value as AssistantExecutionDetail
}
