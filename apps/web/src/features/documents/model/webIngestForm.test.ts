import { describe, expect, it } from 'vitest'
import { catalogLibrary } from '@/shared/api/mocks/fixtures/catalog-library'
import {
  initialWebIngestForm,
  validateWebIngestForm,
  type WebIngestFormValues,
} from './webIngestForm'

const policy = catalogLibrary().webIngestPolicy

function validate(patch: Partial<WebIngestFormValues>) {
  return validateWebIngestForm(
    { ...initialWebIngestForm(policy), seedUrl: 'docs.example.com', ...patch },
    policy,
  )
}

describe('web import settings', () => {
  it('accepts the API limits including zero links from the start page', () => {
    expect(validate({ maxDepth: '0', maxPages: '1' }).request).toMatchObject({
      maxDepth: 0,
      maxPages: 1,
    })
    expect(validate({ maxDepth: '100', maxPages: '10000' }).request).toMatchObject({
      maxDepth: 100,
      maxPages: 10000,
    })
  })

  it.each([
    ['maxDepth', '3.5'],
    ['maxDepth', '-1'],
    ['maxDepth', '101'],
    ['maxPages', ''],
    ['maxPages', '0'],
    ['maxPages', '10001'],
    ['seedUrl', ' '],
    ['seedUrl', 'https://'],
    ['seedUrl', 'ftp://example.org'],
  ])('does not send invalid %s: %s', (field, value) => {
    const result = validate({ [field]: value })
    expect(result.request).toBeNull()
    expect(Object.keys(result.errors)).toEqual([field])
  })

  it('uses the displayed boundary even when the start host changes to an IP', () => {
    const result = validate({ seedUrl: '192.0.2.1', boundaryPolicy: 'same_host_and_subdomains' })
    expect(result.boundaryPolicy).toBe('same_host')
    expect(result.request?.boundaryPolicy).toBe('same_host')
  })

  it('locates invalid patterns by field and line, including blank lines', () => {
    const result = validate({
      crawlAllow: '/docs\n\npath_prefix:docs',
      materializationBlock: 'glob:',
    })
    expect(result.errors).toMatchObject({
      crawlAllow: { code: 'path', line: 3 },
      materializationBlock: { code: 'empty', line: 1 },
    })
    expect(result.rules).toBeNull()
    expect(result.request).toBeNull()
  })
})
