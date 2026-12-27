import { fireEvent, screen } from '@testing-library/react'

import { renderWithProviders } from '../../test-utils'
import { UserProvider } from '../../util/auth'
import Integrate from './Integrate'

const siteId = 'example_site_id'
const embedCode = `<div
  class="polis"
  data-page_id="PAGE_ID"
  data-site_id="${siteId}">
</div>
<script async src="${window.location.origin}/embed.js"></script>`

const renderIntegrate = (user) =>
  renderWithProviders(
    <UserProvider>
      <Integrate />
    </UserProvider>,
    { preloadedState: { user: { user, loading: false, error: null } } }
  )

const mockClipboard = (writeText) => {
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } })
  return writeText
}

describe('Integrate', () => {
  afterEach(() => {
    // Removes only the override set by mockClipboard.
    delete navigator.clipboard
    window.getSelection().removeAllRanges()
  })

  it('offers no code while the user is loading', () => {
    const { container } = renderIntegrate(null)

    expect(screen.getByRole('status')).toHaveTextContent('Loading site ID…')
    expect(container.querySelector('pre code')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Copy code' })).toBeNull()
  })

  it('offers no code when the user has no site_ids', () => {
    const { container } = renderIntegrate({ uid: 123 })

    expect(screen.getByRole('heading', { name: 'Integrate', level: 1 })).toBeInTheDocument()
    expect(screen.getByRole('status')).toHaveTextContent(
      'No site ID is available for this account.'
    )
    expect(container.querySelector('pre code')).toBeNull()
    expect(screen.queryByRole('button', { name: 'Copy code' })).toBeNull()
  })

  it('shows the embed markup as inert text', () => {
    const { container } = renderIntegrate({ uid: 123, site_ids: [siteId] })

    expect(container.querySelector('pre code').textContent).toBe(embedCode)
    expect(container.querySelector('script, .polis')).toBeNull()
  })

  it('copies the embed markup only when asked', async () => {
    const writeText = mockClipboard(jest.fn().mockResolvedValue(undefined))
    renderIntegrate({ uid: 123, site_ids: [siteId] })
    expect(writeText).not.toHaveBeenCalled()

    fireEvent.click(screen.getByRole('button', { name: 'Copy code' }))

    expect(await screen.findByText('Code copied')).toBeInTheDocument()
    expect(writeText).toHaveBeenCalledTimes(1)
    expect(writeText).toHaveBeenCalledWith(embedCode)
  })

  it('selects the embed markup when copying is refused', async () => {
    mockClipboard(jest.fn().mockRejectedValue(new Error('Not allowed')))
    renderIntegrate({ uid: 123, site_ids: [siteId] })

    fireEvent.click(screen.getByRole('button', { name: 'Copy code' }))

    expect(await screen.findByText(/The code is selected/)).toBeInTheDocument()
    expect(window.getSelection().toString()).toBe(embedCode)
    expect(screen.queryByText('Code copied')).toBeNull()
  })
})
