import { useMutation, useQueryClient } from '@tanstack/react-query'
import { queries } from '@/shared/api'
import type { TokenResponse } from '@/shared/api/generated'

/**
 * A successful token write already carries the new state. Apply it to the
 * cached list and detail before refreshing in the background, so a paused or
 * slow list read never holds the confirmation, reveal or focus return open.
 */
export function useAccessMutations() {
  const queryClient = useQueryClient()
  const tokenListKey = queries.listIamTokensQueryKey()
  const writeList = (update: (tokens: TokenResponse[]) => TokenResponse[]) =>
    queryClient.setQueriesData<TokenResponse[]>({ queryKey: tokenListKey }, (tokens) =>
      tokens ? update(tokens) : tokens,
    )
  const refresh = () => {
    void queryClient.invalidateQueries({ queryKey: tokenListKey })
  }

  const mintToken = useMutation({
    ...queries.mintIamTokenMutation(),
    onSuccess: ({ apiToken }) => {
      writeList((tokens) => [
        apiToken,
        ...tokens.filter((token) => token.principalId !== apiToken.principalId),
      ])
      refresh()
    },
  })

  const patchToken = useMutation({
    ...queries.patchIamTokenMutation(),
    onSuccess: (token, variables) => {
      writeList((tokens) =>
        tokens.map((current) => (current.principalId === token.principalId ? token : current)),
      )
      queryClient.setQueryData(queries.getIamTokenQueryKey({ path: variables.path }), token)
      void queryClient.invalidateQueries({
        queryKey: queries.getIamTokenQueryKey({ path: variables.path }),
      })
      refresh()
    },
  })

  const deleteToken = useMutation({
    ...queries.deleteIamTokenMutation(),
    onSuccess: (_result, variables) => {
      writeList((tokens) => tokens.filter((token) => token.principalId !== variables.path.tokenId))
      queryClient.removeQueries({
        queryKey: queries.getIamTokenQueryKey({ path: variables.path }),
      })
      refresh()
    },
  })

  return { deleteToken, mintToken, patchToken }
}
