import { describe, expect, it } from 'vitest'
import { applyFrame, chatMessages, safeMediaSrc, videoResult, type Reply } from './api'

describe('playground replies', () => {
  it('joins a tool call that arrives in pieces', () => {
    const reply: Reply = { content: '', reasoning: '', toolCalls: [], model: '', tokens: null }
    applyFrame(reply, '{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"add","arguments":"{\\"a\\":"}}]}}]}')
    applyFrame(reply, '{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"1}"}}]}}]}')
    expect(reply.toolCalls).toEqual([{ id: 'c1', name: 'add', arguments: '{"a":1}' }])
  })

  it('leaves unanswered tool calls out of the next turn', async () => {
    const messages = await chatMessages(
      [
        { id: '1', role: 'user', content: 'hi' },
        { id: '2', role: 'assistant', content: '', toolCalls: [{ id: 'c1', name: 'add', arguments: '{}' }] },
      ],
      '',
    )
    expect(messages).toEqual([{ role: 'user', content: 'hi' }])
  })

  it('never turns a script URL into a media source', () => {
    expect(safeMediaSrc('javascript:alert(1)')).toBeNull()
    expect(videoResult({ status: 'done', video: { url: 'javascript:alert(1)' } }).videos).toEqual([])
    expect(videoResult({ request_id: 'j' }).status).toBe('pending')
  })
})
