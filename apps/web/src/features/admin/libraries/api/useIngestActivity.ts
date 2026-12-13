import { useQuery } from '@tanstack/react-query'

import { queries, retryContractViolation, validateQueryResponse } from '@/shared/api'
import { mapIngestActivity } from '@/features/admin/libraries/model/ingestActivity'

export function useIngestActivity() {
  const options = queries.getIngestActivityOptions()
  return useQuery({
    ...options,
    queryFn: validateQueryResponse(options.queryFn, mapIngestActivity),
    refetchInterval: 10_000,
    refetchIntervalInBackground: false,
    retry: retryContractViolation,
    select: mapIngestActivity,
  })
}
