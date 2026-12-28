// The pager alone: its arithmetic, its range and page text, and when its
// buttons are enabled, as on edge.
import { fireEvent, render, screen } from '@testing-library/react'

import Pagination from './Pagination'

const renderPager = (pagination, { loading = false } = {}) => {
  const onPageChange = jest.fn()
  const view = render(
    <Pagination pagination={pagination} onPageChange={onPageChange} loading={loading} />
  )
  return { onPageChange, ...view }
}

describe('Pagination', () => {
  it('renders nothing without pagination or with a total of 0', () => {
    expect(renderPager(null).container.firstChild).toBeNull()
    expect(
      renderPager({ limit: 50, offset: 0, total: 0, hasMore: false }).container.firstChild
    ).toBeNull()
  })

  it('a single page shows its range, its page and four disabled buttons', () => {
    renderPager({ limit: 50, offset: 0, total: 3, hasMore: false })
    expect(screen.getByText('Showing 1-3 of 3 items')).toBeInTheDocument()
    expect(screen.getByText('Page 1 of 1')).toBeInTheDocument()
    for (const name of ['First', 'Previous', 'Next', 'Last']) {
      expect(screen.getByText(name)).toBeDisabled()
    }
  })

  it('Next, Last, Previous and First call back with the offset and limit', () => {
    const { onPageChange, rerender } = renderPager({
      limit: 50,
      offset: 50,
      total: 120,
      hasMore: true
    })
    expect(screen.getByText('Showing 51-100 of 120 items')).toBeInTheDocument()
    expect(screen.getByText('Page 2 of 3')).toBeInTheDocument()
    fireEvent.click(screen.getByText('Next'))
    fireEvent.click(screen.getByText('Last'))
    fireEvent.click(screen.getByText('Previous'))
    fireEvent.click(screen.getByText('First'))
    expect(onPageChange.mock.calls).toEqual([
      [100, 50],
      [100, 50],
      [0, 50],
      [0, 50]
    ])
    rerender(
      <Pagination
        pagination={{ limit: 50, offset: 100, total: 120, hasMore: false }}
        onPageChange={onPageChange}
      />
    )
    expect(screen.getByText('Showing 101-120 of 120 items')).toBeInTheDocument()
    expect(screen.getByText('Next')).toBeDisabled()
    expect(screen.getByText('Last')).toBeDisabled()
    expect(screen.getByText('First')).toBeEnabled()
  })

  it('Last, with a total that is a whole number of pages, goes to the start of the last page', () => {
    const { onPageChange } = renderPager({ limit: 50, offset: 0, total: 100, hasMore: true })
    expect(screen.getByText('Page 1 of 2')).toBeInTheDocument()
    fireEvent.click(screen.getByText('Last'))
    expect(onPageChange.mock.calls).toEqual([[50, 50]])
  })

  it('Previous from an offset short of one page goes to 0, not below it', () => {
    const { onPageChange } = renderPager({ limit: 50, offset: 30, total: 120, hasMore: true })
    fireEvent.click(screen.getByText('Previous'))
    expect(onPageChange.mock.calls).toEqual([[0, 50]])
  })

  it('while loading every button is disabled and a click calls nothing', () => {
    const { onPageChange } = renderPager(
      { limit: 50, offset: 50, total: 120, hasMore: true },
      { loading: true }
    )
    for (const name of ['First', 'Previous', 'Next', 'Last']) {
      expect(screen.getByText(name)).toBeDisabled()
      fireEvent.click(screen.getByText(name))
    }
    expect(onPageChange).not.toHaveBeenCalled()
  })

  it('an offset at or past the total shows the computed range and page', () => {
    renderPager({ limit: 50, offset: 100, total: 20, hasMore: false })
    expect(screen.getByText('Showing 101-20 of 20 items')).toBeInTheDocument()
    expect(screen.getByText('Page 3 of 1')).toBeInTheDocument()
  })

  it('the text and buttons are the only content; the labels are the words on edge', () => {
    const { container } = renderPager({ limit: 50, offset: 0, total: 120, hasMore: true })
    expect(container.textContent).toBe('Showing 1-50 of 120 itemsFirstPreviousPage 1 of 3NextLast')
  })
})
