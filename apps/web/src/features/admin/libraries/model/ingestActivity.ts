import type {
  IngestActivityLibraryResponse,
  IngestActivityResponse,
  IngestActivityStageResponse,
} from '@/shared/api/generated'
import { ResponseContractError } from '@/shared/api'

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === 'object' && !Array.isArray(value))
}

function isCount(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0
}

function isStage(value: unknown): value is IngestActivityStageResponse {
  return (
    isRecord(value) &&
    typeof value.stage === 'string' &&
    value.stage.length > 0 &&
    isCount(value.count)
  )
}

function isStages(value: unknown): value is IngestActivityStageResponse[] {
  return Array.isArray(value) && value.every(isStage)
}

function isLibrary(value: unknown): value is IngestActivityLibraryResponse {
  return (
    isRecord(value) &&
    typeof value.libraryId === 'string' &&
    typeof value.libraryName === 'string' &&
    isCount(value.running) &&
    isCount(value.queued) &&
    isCount(value.paused) &&
    isStages(value.stages)
  )
}

/**
 * Refuses a telemetry payload the strip cannot render truthfully.
 *
 * The numbers drive an operational claim about running work, so a missing or
 * mistyped count is a contract failure rather than a zero. Arrays may be empty;
 * every scalar must be present and non-negative.
 */
export function mapIngestActivity(raw: IngestActivityResponse): IngestActivityResponse {
  if (
    !isRecord(raw) ||
    typeof raw.generatedAt !== 'string' ||
    !isCount(raw.running) ||
    !isCount(raw.queued) ||
    !isCount(raw.paused) ||
    !(
      raw.oldestQueuedSeconds === null ||
      (typeof raw.oldestQueuedSeconds === 'number' && raw.oldestQueuedSeconds >= 0)
    ) ||
    !isCount(raw.completedLast15Minutes) ||
    !isCount(raw.failedLast15Minutes) ||
    !(
      raw.averageSecondsLast15Minutes === null ||
      (typeof raw.averageSecondsLast15Minutes === 'number' &&
        Number.isFinite(raw.averageSecondsLast15Minutes) &&
        raw.averageSecondsLast15Minutes >= 0)
    ) ||
    !isStages(raw.stages) ||
    !Array.isArray(raw.libraries) ||
    !raw.libraries.every(isLibrary)
  ) {
    throw new ResponseContractError('ingest activity payload violates the wire contract')
  }
  return raw
}
