import { render, screen, fireEvent } from '@testing-library/react'
import { ThemeUIProvider } from 'theme-ui'

import Conversation from './Conversation'
import theme from '../../theme'

// Wrapper to provide theme context
const renderWithTheme = (component) => {
  return render(
    <ThemeUIProvider theme={theme}>
      <table>
        <tbody>{component}</tbody>
      </table>
    </ThemeUIProvider>
  )
}

describe('Conversation', () => {
  const mockProps = {
    c: {
      topic: 'Test Conversation Topic',
      description: 'This is a test conversation description',
      parent_url: 'https://example.com/embed',
      participant_count: 42
    },
    href: '/m/example',
    goToConversation: jest.fn()
  }

  beforeEach(() => {
    jest.clearAllMocks()
  })

  it('renders without crashing', () => {
    renderWithTheme(<Conversation {...mockProps} />)
    expect(screen.getByText('Test Conversation Topic')).toBeInTheDocument()
  })

  it('displays all conversation information', () => {
    renderWithTheme(<Conversation {...mockProps} showDescription />)
    expect(screen.getByText('Test Conversation Topic')).toBeInTheDocument()
    expect(screen.getByText('This is a test conversation description')).toBeInTheDocument()
    expect(screen.getByText('Embedded on https://example.com/embed')).toBeInTheDocument()
    expect(screen.getByText('42 participants')).toBeInTheDocument()
  })

  it('handles click events', () => {
    renderWithTheme(<Conversation {...mockProps} />)
    const title = screen.getByRole('link', { name: 'Test Conversation Topic' })
    expect(title).toHaveAttribute('href', mockProps.href)
    fireEvent.click(title)
    expect(mockProps.goToConversation).toHaveBeenCalledTimes(1)
  })

  it('does not display parent_url when not provided', () => {
    const propsWithoutUrl = {
      ...mockProps,
      c: { ...mockProps.c, parent_url: null }
    }
    renderWithTheme(<Conversation {...propsWithoutUrl} />)
    expect(screen.queryByText(/Embedded on/)).not.toBeInTheDocument()
  })

  it('handles zero participants correctly', () => {
    const propsWithZeroParticipants = {
      ...mockProps,
      c: { ...mockProps.c, participant_count: 0 }
    }
    renderWithTheme(<Conversation {...propsWithZeroParticipants} />)
    expect(screen.getByText('0 participants')).toBeInTheDocument()
  })
})
