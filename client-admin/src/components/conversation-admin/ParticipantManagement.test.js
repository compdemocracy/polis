import { fireEvent, screen, waitFor } from '@testing-library/react'

import { ConversationDataProvider } from '../../util/conversation_data'
import { renderWithProviders } from '../../test-utils'
import ParticipantManagement, { settingErrorMessage } from './ParticipantManagement'
import PolisNet from '../../util/net'

jest.mock('../../util/net')

const conversationData = {
  conversation_id: 'test123',
  use_xid_whitelist: false,
  xid_required: false,
  loading: false,
  error: null
}

// What the network layer throws for a refused request: the status and the
// response body, as util/net attaches them.
const apiError = (status, body) => {
  const error = new Error(`Polis API Error: PUT /api/v3/conversations failed with status ${status}`)
  error.status = status
  error.responseText = JSON.stringify(body)
  return error
}

const whitelistFixed = () =>
  apiError(409, { error: 'polis_err_xid_whitelist_fixed_after_start', status: 409 })
const otherFailure = () => apiError(500, { error: 'polis_err_update_conversation', status: 500 })

const FIXED_MESSAGE =
  "This setting can't change once participants have joined. Start a new conversation to use a different setting."
const GENERIC_MESSAGE = "Couldn't save this change."

const renderPage = (data = conversationData) =>
  renderWithProviders(
    <ConversationDataProvider>
      <ParticipantManagement />
    </ConversationDataProvider>,
    { preloadedState: { conversationData: data }, route: '/m/test123/participants' }
  )

describe('settingErrorMessage', () => {
  it('names the fixed-after-start refusal and nothing else', () => {
    expect(settingErrorMessage(null)).toBeNull()
    expect(settingErrorMessage(whitelistFixed())).toBe(FIXED_MESSAGE)
    expect(settingErrorMessage(otherFailure())).toBe(GENERIC_MESSAGE)
    expect(settingErrorMessage(new Error('network down'))).toBe(GENERIC_MESSAGE)
  })
})

describe('ParticipantManagement settings', () => {
  let consoleError

  beforeEach(() => {
    jest.clearAllMocks()
    PolisNet.polisGet.mockResolvedValue({ xids: [], pagination: null })
    // The store keeps the thrown Error object; the warning about it is expected.
    consoleError = jest.spyOn(console, 'error').mockImplementation(() => {})
  })

  afterEach(() => {
    consoleError.mockRestore()
  })

  it('explains why the allow list setting cannot change after participants have joined', async () => {
    PolisNet.polisPut.mockRejectedValue(whitelistFixed())
    renderPage()

    fireEvent.click(screen.getByTestId('use_xid_whitelist'))

    expect(await screen.findByTestId('use_xid_whitelist_error')).toHaveTextContent(FIXED_MESSAGE)
    expect(PolisNet.polisPut).toHaveBeenCalledWith(
      '/api/v3/conversations',
      expect.objectContaining({ use_xid_whitelist: true })
    )
    // The setting keeps the value the server holds.
    expect(screen.getByTestId('use_xid_whitelist')).not.toBeChecked()
    expect(screen.queryByText(/polis_err/)).not.toBeInTheDocument()
  })

  it('shows a plain message, with no technical detail, for any other failure', async () => {
    PolisNet.polisPut.mockRejectedValue(otherFailure())
    renderPage()

    fireEvent.click(screen.getByTestId('use_xid_whitelist'))

    expect(await screen.findByTestId('use_xid_whitelist_error')).toHaveTextContent(GENERIC_MESSAGE)
    expect(screen.queryByText(FIXED_MESSAGE)).not.toBeInTheDocument()
    expect(screen.queryByText(/polis_err|500|Polis API Error/)).not.toBeInTheDocument()
  })

  it('shows the message under the setting that was changed', async () => {
    PolisNet.polisPut.mockRejectedValue(otherFailure())
    renderPage()

    fireEvent.click(screen.getByTestId('xid_required'))

    expect(await screen.findByTestId('xid_required_error')).toHaveTextContent(GENERIC_MESSAGE)
    expect(screen.queryByTestId('use_xid_whitelist_error')).not.toBeInTheDocument()
  })

  it('shows the effective XID requirement and preserves the standalone setting', async () => {
    PolisNet.polisPut
      .mockResolvedValueOnce({ ...conversationData, use_xid_whitelist: true })
      .mockResolvedValueOnce(conversationData)
    renderPage()
    const required = screen.getByTestId('xid_required')
    const allowList = screen.getByTestId('use_xid_whitelist')
    fireEvent.click(allowList)
    expect(required).toBeChecked()
    expect(required).toBeDisabled()
    fireEvent.click(allowList)
    await waitFor(() => expect(PolisNet.polisPut).toHaveBeenCalledTimes(2))
    expect(required).not.toBeChecked()
    expect(required).toBeEnabled()
    for (const [, body] of PolisNet.polisPut.mock.calls) {
      expect(body).not.toHaveProperty('xid_required')
    }
  })

  it('keeps the XID requirement locked through a refused allow list change, and sends no change to it', async () => {
    let refuse
    PolisNet.polisPut.mockReturnValueOnce(
      new Promise((resolve, reject) => {
        refuse = reject
      })
    )
    renderPage({ ...conversationData, use_xid_whitelist: true, xid_required: true })
    const required = screen.getByTestId('xid_required')
    const allowList = screen.getByTestId('use_xid_whitelist')

    fireEvent.click(allowList)
    // Read now, asserted after the refusal so that a failure leaves no PUT pending.
    const lockedWhilePending = required.disabled
    fireEvent.click(required)

    refuse(whitelistFixed())
    expect(await screen.findByTestId('use_xid_whitelist_error')).toHaveTextContent(FIXED_MESSAGE)
    fireEvent.click(required)
    await new Promise((resolve) => setTimeout(resolve, 0))

    expect(lockedWhilePending).toBe(true)
    expect(allowList).toBeChecked()
    expect(required).toBeChecked()
    expect(required).toBeDisabled()
    expect(PolisNet.polisPut).toHaveBeenCalledTimes(1)
    expect(PolisNet.polisPut.mock.calls[0][1]).toEqual(
      expect.objectContaining({ use_xid_whitelist: false })
    )
    expect(PolisNet.polisPut.mock.calls[0][1]).not.toHaveProperty('xid_required')
  })

  // An enable that the server may already have applied stays in force until its
  // answer arrives, even when a later click asks for the list to be off again.
  it.each([
    ['saved, then the undo is refused', 'ok', 'refused'],
    ['saved, then the undo is saved', 'ok', 'ok'],
    ['refused, then the undo is saved', 'refused', 'ok']
  ])(
    'keeps the XID requirement locked while an allow list enable is unanswered (%s)',
    async (_, enableOutcome, undoOutcome) => {
      const start = { ...conversationData, use_xid_whitelist: false, xid_required: true }
      const held = []
      const holdPut = () =>
        new Promise((resolve, reject) => {
          held.push({ resolve, reject })
        })
      PolisNet.polisPut
        .mockImplementationOnce(holdPut)
        .mockImplementationOnce(holdPut)
        .mockResolvedValue(start)
      const answer = (i, outcome, listValue) =>
        outcome === 'ok'
          ? held[i].resolve({ ...start, use_xid_whitelist: listValue })
          : held[i].reject(whitelistFixed())
      const { store } = renderPage(start)
      const required = screen.getByTestId('xid_required')
      const allowList = screen.getByTestId('use_xid_whitelist')

      fireEvent.click(allowList)
      fireEvent.click(allowList)
      // Read now, asserted after every answer so that a failure leaves no PUT pending.
      const lockedWhileUnanswered = required.disabled
      fireEvent.click(required)

      answer(0, enableOutcome, true)
      await waitFor(() => expect(held).toHaveLength(2))
      answer(1, undoOutcome, false)
      await waitFor(() => expect(store.getState().conversationData.pending).toEqual([]))
      await new Promise((resolve) => setTimeout(resolve, 0))

      const listInForce = enableOutcome === 'ok' && undoOutcome === 'refused'
      expect(lockedWhileUnanswered).toBe(true)
      expect(PolisNet.polisPut).toHaveBeenCalledTimes(2)
      expect(PolisNet.polisPut.mock.calls.map(([, body]) => body.use_xid_whitelist)).toEqual([
        true,
        false
      ])
      for (const [, body] of PolisNet.polisPut.mock.calls) {
        expect(body).not.toHaveProperty('xid_required')
      }
      expect(allowList.checked).toBe(listInForce)
      expect(required).toBeChecked()
      expect(required.disabled).toBe(listInForce)
    }
  )

  it.each(['xid_required', 'use_xid_whitelist'])(
    'saves a quick undo of %s after the first response',
    async (field) => {
      let finish
      PolisNet.polisPut
        .mockReturnValueOnce(
          new Promise((resolve) => {
            finish = resolve
          })
        )
        .mockResolvedValueOnce(conversationData)
      renderPage()
      const checkbox = screen.getByTestId(field)
      fireEvent.click(checkbox)
      expect(checkbox).toBeChecked()
      fireEvent.click(checkbox)
      expect(checkbox).not.toBeChecked()
      expect(PolisNet.polisPut).toHaveBeenCalledTimes(1)
      finish({ ...conversationData, [field]: true })
      await waitFor(() => expect(PolisNet.polisPut).toHaveBeenCalledTimes(2))
      expect(PolisNet.polisPut.mock.calls[1][1][field]).toBe(false)
      expect(checkbox).not.toBeChecked()
    }
  )

  it('shows nothing when the change is saved, and clears an earlier message', async () => {
    PolisNet.polisPut
      .mockRejectedValueOnce(whitelistFixed())
      .mockResolvedValueOnce({ ...conversationData, use_xid_whitelist: true })
    renderPage()
    const checkbox = screen.getByTestId('use_xid_whitelist')

    fireEvent.click(checkbox)
    await screen.findByTestId('use_xid_whitelist_error')

    fireEvent.click(checkbox)
    await waitFor(() => {
      expect(screen.queryByTestId('use_xid_whitelist_error')).not.toBeInTheDocument()
    })
    expect(checkbox).toBeChecked()
  })
})
