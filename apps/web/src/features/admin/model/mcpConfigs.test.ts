import { describe, expect, it } from 'vitest'
import { getMcpConfigs } from './mcpConfigs'

const origin = 'https://ironrag.example.test'
const mcpUrl = `${origin}/v1/mcp`

function configFor(name: string): string {
  const config = getMcpConfigs(origin).find((entry) => entry.name === name)
  if (!config) throw new Error(`missing config for ${name}`)
  return config.config
}

function openClawArguments(config: string): { name: string; definition: unknown } {
  const match = config.match(/^openclaw mcp set (\S+) '(.*)'$/)
  const name = match?.[1]
  const definitionJson = match?.[2]
  if (!name || definitionJson === undefined) {
    throw new Error(`unexpected OpenClaw command: ${config}`)
  }
  return { name, definition: JSON.parse(definitionJson) }
}

describe('getMcpConfigs', () => {
  it('returns all seven production client snippets for the current origin', () => {
    const configs = getMcpConfigs(origin)
    expect(configs).toHaveLength(7)
    expect(configs.map((config) => config.name)).toEqual([
      'Claude Code',
      'Claude Desktop',
      'Cursor',
      'Codex',
      'VS Code',
      'OpenClaw',
      'Hermes',
    ])
    expect(configs.every((config) => config.config.includes(mcpUrl))).toBe(true)
  })

  it('uses the documented Claude Code flag order without diff artefacts', () => {
    const config = configFor('Claude Code')
    expect(config).not.toMatch(/^\s*\+/m)
    expect(config).toBe(
      `claude mcp add --transport http ironrag ${mcpUrl} \\\n  --header "Authorization: Bearer $IRONRAG_MCP_TOKEN"`,
    )
  })

  it('passes the Streamable HTTP transport and bearer header to Claude Code', () => {
    const [command, header] = configFor('Claude Code').split('\n')
    if (command === undefined || header === undefined) {
      throw new Error('expected a two-line Claude Code command')
    }
    expect(command.trimEnd().endsWith('\\')).toBe(true)
    expect(command.slice(0, -1).trimEnd().split(' ')).toEqual([
      'claude',
      'mcp',
      'add',
      '--transport',
      'http',
      'ironrag',
      mcpUrl,
    ])
    expect(header).toBe('  --header "Authorization: Bearer $IRONRAG_MCP_TOKEN"')
  })

  it('saves an OpenClaw definition whose bearer header references the environment', () => {
    const { name, definition } = openClawArguments(configFor('OpenClaw'))
    expect(name).toBe('ironrag')
    expect(definition).toEqual({
      url: mcpUrl,
      transport: 'streamable-http',
      headers: { Authorization: 'Bearer ${IRONRAG_MCP_TOKEN}' },
    })
  })
})
