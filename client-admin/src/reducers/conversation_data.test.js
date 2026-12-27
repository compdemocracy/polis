import { configureStore } from '@reduxjs/toolkit'
import conversationData from './conversation_data'
import {
  handleConversationDataUpdate,
  optimisticConversationDataUpdateOnTyping,
  populateConversationDataStore,
  resetMetadataStore
} from '../actions'
import PolisNet from '../util/net'

jest.mock('../util/net', () => ({ polisGet: jest.fn(), polisPut: jest.fn() }))

describe('Conversation requests', () => {
  let store
  const load = (id) => store.dispatch(populateConversationDataStore(id))
  const current = () => store.getState().conversationData

  beforeEach(() => {
    jest.clearAllMocks()
    store = configureStore({ reducer: { conversationData } })
  })

  const edit = (field, value) =>
    store.dispatch(optimisticConversationDataUpdateOnTyping(current(), field, value))
  const save = (field, value) =>
    store.dispatch(handleConversationDataUpdate(current(), field, value))

  it('keeps new typing when the previous save returns a whole conversation', async () => {
    const original = { conversation_id: 'one', topic: 'Before', description: 'Original' }
    PolisNet.polisGet.mockResolvedValueOnce(original)
    await load('one')
    PolisNet.polisPut
      .mockResolvedValueOnce({ ...original, topic: 'First' })
      .mockResolvedValueOnce({ ...original, topic: 'Second' })
    edit('topic', 'First')
    const saving = save('topic', 'First')
    edit('description', 'Still typing')
    edit('topic', 'Second')
    expect(current().loading).toBe(true)
    await saving
    expect(current()).toMatchObject({ topic: 'Second', description: 'Still typing' })
    await save('topic', 'Second')
    expect(PolisNet.polisPut.mock.calls[1][1]).not.toHaveProperty('description')
    expect(current().drafts).toEqual({ description: 'Still typing' })
    expect(current().description).toBe('Still typing')
  })

  it('orders quick changes and keeps the switches the PUT handler defaults to false', async () => {
    const initial = {
      conversation_id: 'one',
      is_draft: true,
      is_data_open: true,
      owner_sees_participation_stats: true,
      treevite_enabled: false,
      topics_enabled: true
    }
    PolisNet.polisGet.mockResolvedValueOnce({ ...initial, description: 'Text' })
    await load('one')
    const first = { ...initial, treevite_enabled: true }
    const second = { ...first, strict_moderation: true }
    PolisNet.polisPut.mockResolvedValueOnce(first).mockResolvedValueOnce(second)
    const a = save('treevite_enabled', true)
    const b = save('strict_moderation', true)
    expect(PolisNet.polisPut).toHaveBeenCalledTimes(1)
    await Promise.all([a, b])
    expect(PolisNet.polisPut.mock.calls[0][1]).toEqual(first)
    expect(PolisNet.polisPut.mock.calls[1][1]).toEqual(second)
    expect(current()).toMatchObject({ ...second, loading: false, pending: [] })
  })

  it('does not resend a refused setting or lose the error when the next save succeeds', async () => {
    const initial = { conversation_id: 'one', treevite_enabled: false, is_active: true }
    const refused = { status: 409 }
    PolisNet.polisGet.mockResolvedValueOnce(initial)
    await load('one')
    PolisNet.polisPut
      .mockRejectedValueOnce(refused)
      .mockResolvedValueOnce({ ...initial, is_active: false })
      .mockResolvedValueOnce({ ...initial, is_active: false, treevite_enabled: true })
    await Promise.all([save('treevite_enabled', true), save('is_active', false)])
    expect(PolisNet.polisPut.mock.calls[1][1].treevite_enabled).toBe(false)
    expect(current()).toMatchObject({
      treevite_enabled: false,
      is_active: false,
      saveErrors: { treevite_enabled: refused }
    })
    await save('treevite_enabled', true)
    expect(current()).toMatchObject({ treevite_enabled: true, saveErrors: {}, error: null })
  })

  it('waits for the last save when reopening the same conversation', async () => {
    const initial = { conversation_id: 'one', topic: 'Before' }
    const edited = { ...initial, topic: 'Edited' }
    PolisNet.polisGet.mockResolvedValueOnce(initial).mockResolvedValueOnce(edited)
    await load('one')
    PolisNet.polisPut.mockResolvedValueOnce(edited)
    const saving = save('topic', 'Edited')
    store.dispatch(resetMetadataStore())
    const loading = load('one')
    expect(PolisNet.polisGet).toHaveBeenCalledTimes(1)
    await Promise.all([saving, loading])
    expect(PolisNet.polisGet).toHaveBeenCalledTimes(2)
    expect(current()).toMatchObject({ topic: 'Edited', loading: false, pending: [] })
  })

  it('only retries after failure and never shares previous data while loading', async () => {
    PolisNet.polisGet
      .mockResolvedValueOnce({ conversation_id: 'old', topic: 'Earlier', is_owner: true })
      .mockRejectedValueOnce({ status: 503 })
      .mockResolvedValueOnce({ conversation_id: 'new', topic: 'Later' })
    await load('old')
    await load('old')
    expect(PolisNet.polisGet).toHaveBeenCalledTimes(1)
    const requested = load('new')
    load('new')
    expect(current().topic).toBeUndefined()
    expect(current().is_owner).toBeUndefined()
    await requested
    expect(current()).toMatchObject({ loading: false, loadFailed: true })
    await load('new')
    expect(current()).toMatchObject({ loading: false, topic: 'Later', error: null })
    expect(current().loadFailed).toBeFalsy()
    expect(PolisNet.polisGet).toHaveBeenCalledTimes(3)
  })

  it('ignores a late response after leaving and reopening the same conversation', async () => {
    let resolveOld
    PolisNet.polisGet
      .mockReturnValueOnce(
        new Promise((resolve) => {
          resolveOld = resolve
        })
      )
      .mockResolvedValueOnce({ conversation_id: 'same', topic: 'Current' })
    const first = load('same')
    store.dispatch(resetMetadataStore())
    await load('same')
    resolveOld({ conversation_id: 'same', topic: 'Obsolete' })
    await first
    expect(current().topic).toBe('Current')
  })

  it('keeps a failed draft during a sign-in redirect and clears it on retry', async () => {
    const initial = { conversation_id: 'one', topic: 'Before' }
    PolisNet.polisGet.mockResolvedValueOnce(initial)
    await load('one')
    const unauthorized = Object.assign(new Error('Please sign in'), { status: 401 })
    const warning = jest.spyOn(console, 'error').mockImplementation(() => {})
    try {
      PolisNet.polisPut
        .mockResolvedValueOnce(unauthorized)
        .mockResolvedValueOnce({ ...initial, topic: 'After' })
      edit('topic', 'After')
      await save('topic', 'After')
      expect(current().drafts).toEqual({ topic: 'After' })
      expect(current().saveErrors.topic).toBe(unauthorized)
      await save('topic', 'After')
      expect(current()).toMatchObject({ topic: 'After', saveErrors: {}, error: null })
      expect(current().drafts).toEqual({})
    } finally {
      warning.mockRestore()
    }
  })

  it('keeps a queued switch and the close warning after leaving the conversation', async () => {
    const closing = () => window.dispatchEvent(new Event('beforeunload', { cancelable: true }))
    const initial = { conversation_id: 'one', topic: 'Before', is_active: true }
    PolisNet.polisGet.mockResolvedValueOnce(initial)
    await load('one')
    let finishTopic
    PolisNet.polisPut
      .mockReturnValueOnce(
        new Promise((resolve) => {
          finishTopic = resolve
        })
      )
      .mockResolvedValueOnce({ ...initial, topic: 'After', is_active: false })
    expect(closing()).toBe(true)
    const topic = save('topic', 'After')
    const closed = save('is_active', false)
    // Choosing All conversations unmounts the conversation and resets its store.
    store.dispatch(resetMetadataStore())
    const closedWhileQueued = closing()
    finishTopic({ ...initial, topic: 'After' })
    await Promise.all([topic, closed])
    expect(closedWhileQueued).toBe(false)
    expect(PolisNet.polisPut).toHaveBeenCalledTimes(2)
    expect(PolisNet.polisPut.mock.calls[1][1]).toMatchObject({
      conversation_id: 'one',
      is_active: false
    })
    expect(closing()).toBe(true)
  })

  it.each(['topic', 'description'])(
    'keeps the latest %s draft through an older equal save and retries it',
    async (field) => {
      const initial = { conversation_id: 'one', [field]: 'Before' }
      PolisNet.polisGet.mockResolvedValueOnce(initial)
      await load('one')
      let finishFirst
      PolisNet.polisPut
        .mockReturnValueOnce(
          new Promise((resolve) => {
            finishFirst = resolve
          })
        )
        .mockResolvedValueOnce({ ...initial, [field]: 'B' })
        .mockRejectedValueOnce({ status: 503 })
        .mockResolvedValueOnce({ ...initial, [field]: 'A' })
      const saves = []
      for (const value of ['A', 'B', 'A']) {
        edit(field, value)
        saves.push(save(field, value))
      }
      finishFirst({ ...initial, [field]: 'A' })
      await Promise.all(saves)
      expect(current()[field]).toBe('A')
      expect(current().drafts).toEqual({ [field]: 'A' })
      expect(current().saveErrors[field]).toEqual({ status: 503 })
      await save(field, current()[field])
      expect(PolisNet.polisPut.mock.calls[3][1][field]).toBe('A')
      expect(current()).toMatchObject({ [field]: 'A', drafts: {}, saveErrors: {}, error: null })
    }
  )

  it('keeps a late save from replacing a different conversation', async () => {
    let finishSave
    PolisNet.polisGet
      .mockResolvedValueOnce({ conversation_id: 'first' })
      .mockResolvedValueOnce({ conversation_id: 'second', topic: 'Current' })
    await load('first')
    PolisNet.polisPut.mockReturnValueOnce(
      new Promise((resolve) => {
        finishSave = resolve
      })
    )
    const saving = store.dispatch(handleConversationDataUpdate(current(), 'topic', 'Edited'))
    await load('second')
    finishSave({ conversation_id: 'first', topic: 'Edited' })
    await saving
    expect(current()).toMatchObject({ conversation_id: 'second', topic: 'Current' })
  })
})
