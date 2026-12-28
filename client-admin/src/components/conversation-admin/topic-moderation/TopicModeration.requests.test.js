// The hidden topic moderation screens' requests, read at the transport, from
// the direct address (the navigation link is commented out). Each accept and
// reject sends what this subtree's code sends: POST /api/v3/topicMod/moderate
// with { conversation_id, topic_key, action } from the topic list, and with
// { conversation_id, comment_ids, action } from a topic's comments, the ids in
// the order they were selected; a successful answer re-reads the list, any
// other answer or a failed fetch reads nothing more. The reads are plain
// fetches without the sign-in token; the moderation POST carries it.
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { Provider } from 'react-redux'
import { configureStore } from '@reduxjs/toolkit'
import { BrowserRouter } from 'react-router'
import { ThemeUIProvider } from 'theme-ui'

import { mockAuth } from '../../../test-utils'
import { recordRequests, reply, deferred } from '../../../test-request-recorder'
import { resetOpsAccessForTests } from '../../ops/useOpsAccess'
import rootReducer from '../../../reducers'
import theme from '../../../theme'

jest.mock('react-oidc-context', () => ({
  useAuth: () => mockAuth
}))

const USER = { uid: 4242, email: 'owner@example.invalid' }
const MODERATE = '/api/v3/topicMod/moderate'
const TOPICS = 'GET /api/v3/topicMod/topics?conversation_id=convA'
const COMMENTS = 'GET /api/v3/topicMod/topics/layer0_0/comments?conversation_id=convA'

const TOPIC_DATA = {
  status: 'success',
  topics_by_layer: {
    0: {
      0: {
        topic_key: 'layer0_0',
        topic_name: 'A made-up topic',
        moderation: { status: 'pending', comment_count: 3 }
      },
      1: {
        topic_name: 'Another made-up topic',
        moderation: { status: 'accepted', comment_count: 1 }
      },
      2: {
        topic_key: 'layer0_2',
        topic_name: 'A third made-up topic',
        moderation: { status: 'rejected', comment_count: 0 }
      }
    }
  }
}

const COMMENT_DATA = {
  status: 'success',
  comments: [
    { comment_id: 11, comment_text: 'Made-up comment eleven', cluster_id: 0, layer_id: 0 },
    { comment_id: 7, comment_text: 'Made-up comment seven', cluster_id: 0, layer_id: 0 },
    { comment_id: 3, comment_text: 'Made-up comment three', cluster_id: 0, layer_id: 0 }
  ]
}

const STATS_DATA = {
  status: 'success',
  stats: { total_topics: 3, pending: 1, accepted: 1, rejected: 1 }
}

const PROXIMITY_DATA = { status: 'success', proximity_data: [] }

const answers =
  ({
    entitled = true,
    topics = TOPIC_DATA,
    comments = COMMENT_DATA,
    moderate = { status: 'success' },
    stats = STATS_DATA,
    proximity = PROXIMITY_DATA
  } = {}) =>
  (request) => {
    const pick = (answer) => (typeof answer === 'function' ? answer(request) : answer)
    if (
      request.method === 'GET' &&
      /^\/api\/v3\/topicMod\/topics\/[^/]+\/comments$/.test(request.path)
    ) {
      return pick(comments)
    }
    switch (`${request.method} ${request.path}`) {
      case 'GET /api/v3/users':
        return USER
      case 'GET /api/v3/delphi/me':
        return { delphi_entitled: entitled }
      case 'GET /api/v3/ops/whoami':
        return reply(404)
      case 'GET /api/v3/conversations':
        return {
          conversation_id: 'convA',
          topic: 'A made-up conversation',
          is_active: true,
          is_mod: true,
          is_owner: true,
          treevite_enabled: false
        }
      case 'GET /api/v3/topicMod/topics':
        return pick(topics)
      case `POST ${MODERATE}`:
        return pick(moderate)
      case 'GET /api/v3/topicMod/stats':
        return pick(stats)
      case 'GET /api/v3/topicMod/proximity':
        return pick(proximity)
      default:
        return reply(404)
    }
  }

let net
let App
const originalEnv = process.env

beforeAll(() => {
  process.env = {
    ...originalEnv,
    POLIS_BUILD_INFO: { version_display: '0.0.0+test', commit: 'abc1234', distance: 0 }
  }
  App = require('../../../app').default
})

afterAll(() => {
  process.env = originalEnv
})

const renderAt = (route, options) => {
  net = recordRequests({ respond: answers(options) })
  window.history.pushState({}, 'Test page', route)
  const store = configureStore({ reducer: rootReducer })
  return render(
    <ThemeUIProvider theme={theme}>
      <Provider store={store}>
        <BrowserRouter>
          <App />
        </BrowserRouter>
      </Provider>
    </ThemeUIProvider>
  )
}

const settle = () => act(async () => new Promise((resolve) => setTimeout(resolve, 0)))
const count = (line) => net.lines().filter((l) => l === line).length
const moderations = () => net.requests.filter((r) => r.path === MODERATE)
const body = (fields) => JSON.stringify(fields)

beforeEach(() => {
  resetOpsAccessForTests()
  mockAuth.isLoading = false
  mockAuth.isAuthenticated = true
  mockAuth.error = null
  jest.spyOn(console, 'log').mockImplementation(() => {})
  jest.spyOn(console, 'error').mockImplementation(() => {})
  jest.spyOn(console, 'warn').mockImplementation(() => {})
})

afterEach(() => {
  net.restore()
  jest.restoreAllMocks()
})

describe('the topic list, from its direct address', () => {
  const loaded = async (options) => {
    renderAt('/m/convA/topics', options)
    await screen.findByText('A made-up topic')
    await settle()
  }

  // Topic rows in layer order; each has Accept and Reject in that order.
  const buttons = (name) => screen.getAllByRole('button', { name })

  it('reads the topics once, as a plain fetch without the token, and writes nothing', async () => {
    await loaded()
    expect(count(TOPICS)).toBe(1)
    const read = net.requests.find((r) => r.path === '/api/v3/topicMod/topics')
    expect(read.auth).toBeNull()
    expect(net.writes()).toEqual([])
  })

  it.each([
    ['Accept', 'accept'],
    ['Reject', 'reject']
  ])(
    '%s on a pending topic sends its key and the action once, then reads the topics once',
    async (name, action) => {
      await loaded()
      net.clear()
      fireEvent.click(buttons(name)[0])
      await waitFor(() => expect(count(TOPICS)).toBe(1))
      await settle()
      expect(net.lines()).toEqual([`POST ${MODERATE}`, TOPICS])
      const [post] = moderations()
      expect(post.query).toBe('')
      expect(post.auth).toBe('Bearer made-up-access-token')
      expect(Object.keys(post.body)).toEqual(['conversation_id', 'topic_key', 'action'])
      expect(post.rawBody).toBe(body({ conversation_id: 'convA', topic_key: 'layer0_0', action }))
    }
  )

  it('a topic without a key sends the layer and cluster as its key', async () => {
    await loaded()
    net.clear()
    // The second topic is accepted already, so its Reject is the one enabled control.
    fireEvent.click(buttons('Reject')[1])
    await waitFor(() => expect(moderations()).toHaveLength(1))
    expect(moderations()[0].rawBody).toBe(
      body({ conversation_id: 'convA', topic_key: '0_1', action: 'reject' })
    )
  })

  it('Accept on an accepted topic and Reject on a rejected one are disabled and send nothing', async () => {
    await loaded()
    expect(buttons('Accept')[1]).toBeDisabled()
    expect(buttons('Reject')[2]).toBeDisabled()
    net.clear()
    fireEvent.click(buttons('Accept')[1])
    fireEvent.click(buttons('Reject')[2])
    await settle()
    expect(net.requests).toEqual([])
  })

  it('accept then reject on the same topic sends two requests in that order', async () => {
    const held = []
    await loaded({
      moderate: () => {
        const d = deferred()
        held.push(d)
        return d.promise
      }
    })
    net.clear()
    fireEvent.click(buttons('Accept')[0])
    fireEvent.click(buttons('Reject')[0])
    await waitFor(() => expect(moderations()).toHaveLength(2))
    expect(moderations().map((r) => r.body.action)).toEqual(['accept', 'reject'])
    expect(count(TOPICS)).toBe(0)
    await act(async () => held[0].resolve({ status: 'success' }))
    await act(async () => held[1].resolve({ status: 'success' }))
    await waitFor(() => expect(count(TOPICS)).toBe(2))
  })

  it('an answer other than success reads nothing more', async () => {
    await loaded({ moderate: { status: 'error', message: 'made-up' } })
    net.clear()
    fireEvent.click(buttons('Accept')[0])
    await waitFor(() => expect(moderations()).toHaveLength(1))
    await settle()
    await settle()
    expect(net.lines()).toEqual([`POST ${MODERATE}`])
  })

  it('a refused POST (status 500, no success field) reads nothing more', async () => {
    await loaded({ moderate: reply(500, { error: 'made-up' }) })
    net.clear()
    fireEvent.click(buttons('Reject')[0])
    await waitFor(() => expect(moderations()).toHaveLength(1))
    await settle()
    await settle()
    expect(net.lines()).toEqual([`POST ${MODERATE}`])
  })

  it('a failed fetch reads nothing more', async () => {
    await loaded({
      moderate: () => {
        throw new TypeError('Failed to fetch')
      }
    })
    net.clear()
    fireEvent.click(buttons('Accept')[0])
    await waitFor(() => expect(moderations()).toHaveLength(1))
    await settle()
    await settle()
    expect(net.lines()).toEqual([`POST ${MODERATE}`])
  })

  it('choosing a layer and expanding a topic send nothing', async () => {
    await loaded()
    net.clear()
    fireEvent.click(screen.getByRole('button', { name: 'All Layers' }))
    fireEvent.click(screen.getAllByRole('button', { name: '+' })[0])
    await settle()
    expect(net.requests).toEqual([])
  })

  it('without Polis 2 and with no sign-up screen shows no Pro link and reads no topics', async () => {
    renderAt('/m/convA/topics', { entitled: false })
    await screen.findByText('Topic moderation is not enabled for this conversation.')
    expect(screen.queryByRole('link', { name: 'pro.pol.is' })).not.toBeInTheDocument()
    expect(screen.queryByRole('link', { name: 'Polis 2' })).not.toBeInTheDocument()
    await settle()
    expect(net.lines().filter((l) => l.includes('topicMod'))).toEqual([])
    expect(net.writes()).toEqual([])
  })
})

describe("a topic's comments, from their direct address", () => {
  const loaded = async (options) => {
    renderAt('/m/convA/topics/topic/layer0_0', options)
    await screen.findByText('Made-up comment eleven')
    await settle()
  }

  const acceptSelected = () => screen.getByRole('button', { name: 'Accept Selected' })
  const rejectSelected = () => screen.getByRole('button', { name: 'Reject Selected' })
  // The select-all box first, then one per comment in the order shown.
  const boxes = () => screen.getAllByRole('checkbox')

  it('reads the comments once, as a plain fetch without the token', async () => {
    await loaded()
    expect(count(COMMENTS)).toBe(1)
    expect(net.requests.find((r) => r.path.endsWith('/comments')).auth).toBeNull()
    expect(net.writes()).toEqual([])
  })

  it('with nothing selected both actions are disabled and send nothing', async () => {
    await loaded()
    expect(acceptSelected()).toBeDisabled()
    expect(rejectSelected()).toBeDisabled()
    net.clear()
    fireEvent.click(acceptSelected())
    fireEvent.click(rejectSelected())
    await settle()
    expect(net.requests).toEqual([])
  })

  it.each([
    ['Accept Selected', 'accept'],
    ['Reject Selected', 'reject']
  ])(
    '%s sends the selected ids in the order chosen, then reads the comments once',
    async (name, action) => {
      await loaded()
      net.clear()
      fireEvent.click(boxes()[2]) // comment 7
      fireEvent.click(boxes()[1]) // comment 11
      expect(net.requests).toEqual([])
      fireEvent.click(screen.getByRole('button', { name }))
      await waitFor(() => expect(count(COMMENTS)).toBe(1))
      await settle()
      expect(net.lines()).toEqual([`POST ${MODERATE}`, COMMENTS])
      const [post] = moderations()
      expect(post.query).toBe('')
      expect(post.auth).toBe('Bearer made-up-access-token')
      expect(Object.keys(post.body)).toEqual(['conversation_id', 'comment_ids', 'action'])
      expect(post.rawBody).toBe(body({ conversation_id: 'convA', comment_ids: [7, 11], action }))
    }
  )

  it('a click on a comment card selects it once, and a second click deselects it', async () => {
    await loaded()
    net.clear()
    fireEvent.click(screen.getByText('Made-up comment three'))
    fireEvent.click(screen.getByText('Made-up comment seven'))
    fireEvent.click(screen.getByText('Made-up comment seven'))
    fireEvent.click(acceptSelected())
    await waitFor(() => expect(moderations()).toHaveLength(1))
    expect(moderations()[0].body.comment_ids).toEqual([3])
  })

  it('Select All sends every comment in the order listed', async () => {
    await loaded()
    net.clear()
    fireEvent.click(boxes()[0])
    fireEvent.click(rejectSelected())
    await waitFor(() => expect(moderations()).toHaveLength(1))
    expect(moderations()[0].rawBody).toBe(
      body({ conversation_id: 'convA', comment_ids: [11, 7, 3], action: 'reject' })
    )
  })

  it('the selection clears with the re-read, so the next action needs a new selection', async () => {
    await loaded()
    fireEvent.click(boxes()[1])
    fireEvent.click(acceptSelected())
    await waitFor(() => expect(count(COMMENTS)).toBe(2))
    await screen.findByText('Made-up comment eleven')
    await settle()
    expect(acceptSelected()).toBeDisabled()
    expect(moderations()).toHaveLength(1)
  })

  it('an answer other than success keeps the selection and reads nothing more', async () => {
    await loaded({ moderate: { status: 'error', message: 'made-up' } })
    net.clear()
    fireEvent.click(boxes()[3])
    fireEvent.click(acceptSelected())
    await waitFor(() => expect(moderations()).toHaveLength(1))
    await settle()
    expect(net.lines()).toEqual([`POST ${MODERATE}`])
    fireEvent.click(acceptSelected())
    await waitFor(() => expect(moderations()).toHaveLength(2))
    expect(moderations().map((r) => r.body.comment_ids)).toEqual([[3], [3]])
  })

  it('a failed fetch reads nothing more', async () => {
    await loaded({
      moderate: () => {
        throw new TypeError('Failed to fetch')
      }
    })
    net.clear()
    fireEvent.click(boxes()[1])
    fireEvent.click(rejectSelected())
    await waitFor(() => expect(moderations()).toHaveLength(1))
    await settle()
    await settle()
    expect(net.lines()).toEqual([`POST ${MODERATE}`])
  })

  it('a key with reserved characters is sent encoded in the comments read', async () => {
    renderAt(`/m/convA/topics/topic/${encodeURIComponent('layer 0/1')}`)
    await waitFor(() =>
      expect(net.lines()).toContain(
        'GET /api/v3/topicMod/topics/layer%200%2F1/comments?conversation_id=convA'
      )
    )
  })
})

describe('the statistics and the proximity map, from their direct addresses', () => {
  const topicReads = () => net.lines().filter((l) => l.includes('/api/v3/topicMod/'))

  it('the statistics read once, as a plain fetch without the token, and write nothing', async () => {
    renderAt('/m/convA/topics/stats')
    await screen.findByText('Topic Moderation Statistics')
    await settle()
    expect(topicReads()).toEqual(['GET /api/v3/topicMod/stats?conversation_id=convA'])
    expect(net.requests.find((r) => r.path === '/api/v3/topicMod/stats').auth).toBeNull()
    expect(net.writes()).toEqual([])
  })

  it('the proximity map reads layer 0, then once more for each layer chosen', async () => {
    renderAt('/m/convA/topics/proximity')
    await screen.findByText('Proximity Visualization')
    await settle()
    expect(topicReads()).toEqual([
      'GET /api/v3/topicMod/proximity?conversation_id=convA&layer_id=0'
    ])
    fireEvent.change(screen.getByRole('combobox'), { target: { value: '1' } })
    await waitFor(() => expect(topicReads()).toHaveLength(2))
    await screen.findByText('Proximity Visualization')
    await settle()
    expect(topicReads()).toEqual([
      'GET /api/v3/topicMod/proximity?conversation_id=convA&layer_id=0',
      'GET /api/v3/topicMod/proximity?conversation_id=convA&layer_id=1'
    ])
    expect(net.requests.filter((r) => r.path.includes('/topicMod/')).every((r) => !r.auth)).toBe(
      true
    )
    expect(net.writes()).toEqual([])
  })
})
