import { describe, expect, it } from 'vitest'

import { parseWebIngestPatternText } from '@/shared/lib/webIngestPatterns'
import { evaluateWebIngestUrlFilter } from './webIngestPreview'

describe('web import preview', () => {
  it('matches path_prefix against the URL path', () => {
    const filter = {
      allowPatterns: parseWebIngestPatternText('path_prefix:/pages/viewpage.action'),
      blockPatterns: [],
    }

    expect(
      evaluateWebIngestUrlFilter(
        'https://docs.example.com/pages/viewpage.action?pageId=123',
        filter,
      ),
    ).toMatchObject({
      passes: true,
      status: 'allowed',
      matchedPattern: {
        kind: 'path_prefix',
        value: '/pages/viewpage.action',
      },
    })
  })

  it('keeps glob semantics aligned with backend full-URL matching', () => {
    const filter = {
      allowPatterns: parseWebIngestPatternText('glob:/pages/viewpage.action*'),
      blockPatterns: [],
    }

    expect(
      evaluateWebIngestUrlFilter(
        'https://docs.example.com/pages/viewpage.action?pageId=123',
        filter,
      ),
    ).toMatchObject({
      passes: false,
      status: 'no_allow_match',
    })
  })

  it('lets block patterns override allow patterns', () => {
    const filter = {
      allowPatterns: parseWebIngestPatternText('path_prefix:/pages/'),
      blockPatterns: parseWebIngestPatternText(
        'url_prefix:https://docs.example.com/pages/archive/',
      ),
    }

    expect(
      evaluateWebIngestUrlFilter(
        'https://docs.example.com/pages/archive/viewpage.action?pageId=123',
        filter,
      ),
    ).toMatchObject({
      passes: false,
      status: 'blocked',
      matchedPattern: {
        kind: 'url_prefix',
        value: 'https://docs.example.com/pages/archive/',
      },
    })
  })
})
