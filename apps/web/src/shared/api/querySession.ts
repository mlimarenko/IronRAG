import { z } from 'zod'
import type { AssistantSessionListItem } from './generated'
import { ResponseContractError } from './runtime'

const createdSession = z.object({
  id: z.uuid(),
  workspaceId: z.string().min(1),
  libraryId: z.string().min(1),
  conversationState: z.literal('active'),
  turnCount: z.literal(0),
  title: z.string(),
  createdAt: z.iso.datetime({ offset: true }),
  updatedAt: z.iso.datetime({ offset: true }),
})

export function readCreatedSession(
  status: number | undefined,
  body: unknown,
  workspaceId: string,
  libraryId: string,
): AssistantSessionListItem {
  const result = createdSession.safeParse(body)
  if (
    status !== 201 ||
    !result.success ||
    result.data.workspaceId !== workspaceId ||
    result.data.libraryId !== libraryId
  ) {
    throw new ResponseContractError('Expected a new conversation in the selected library')
  }
  return result.data
}
