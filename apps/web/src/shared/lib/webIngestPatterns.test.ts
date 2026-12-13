import { describe, expect, it } from 'vitest'
import { parseWebIngestPatternText } from './webIngestPatterns'

describe('library and import URL rules', () => {
  it('infers the type without mistaking URL schemes for explicit prefixes', () => {
    expect(
      parseWebIngestPatternText(
        'https://docs.example.test\nhttp://a.test/x\n/manuals\n**/*.pdf\nglob: **/*.md',
      ),
    ).toEqual([
      { kind: 'url_prefix', value: 'https://docs.example.test' },
      { kind: 'url_prefix', value: 'http://a.test/x' },
      { kind: 'path_prefix', value: '/manuals' },
      { kind: 'glob', value: '**/*.pdf' },
      { kind: 'glob', value: '**/*.md' },
    ])
  })

  it.each([
    ['regex:^/private', 'kind'],
    ['glob:    ', 'empty'],
    ['path_prefix:docs/', 'path'],
    ['url_prefix:docs.example.com', 'url'],
    ['a'.repeat(2049), 'tooLong'],
    ['я'.repeat(1025), 'tooLong'],
  ])('reports the original line for case %#', (rule, code) => {
    expect(() => parseWebIngestPatternText(`/manuals\n\n${rule}`)).toThrow(
      expect.objectContaining({ code, line: 3 }),
    )
  })

  it('deduplicates equivalent rules and keeps the imported source when adding another line', () => {
    const saved = { kind: 'path_prefix', value: '/docs', source: 'import' }
    expect(parseWebIngestPatternText('/docs\npath_prefix: /docs\n/public', [saved])).toEqual([
      saved,
      { kind: 'path_prefix', value: '/public' },
    ])
  })
})
