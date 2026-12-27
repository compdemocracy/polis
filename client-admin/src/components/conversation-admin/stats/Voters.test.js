import { render, screen } from '@testing-library/react'
import { ThemeUIProvider } from 'theme-ui'
import theme from '../../../theme'
import Commenters from './Commenters'
import { cumulativePoints, dailyTotals } from './MonitorChart'
import Voters from './Voters'

// Wrapper to provide theme context
const renderWithTheme = (component) => {
  return render(<ThemeUIProvider theme={theme}>{component}</ThemeUIProvider>)
}

describe('Voters', () => {
  it('does not render with empty data', () => {
    const { container } = renderWithTheme(
      <Voters
        firstVoteTimes={[]}
        size={500}
        margin={{ top: 20, right: 20, bottom: 50, left: 70 }}
      />
    )

    // Should not render anything
    expect(container.firstChild).toBeNull()
  })

  it('does not render with single data point', () => {
    const { container } = renderWithTheme(
      <Voters
        firstVoteTimes={[1234567890]}
        size={500}
        margin={{ top: 20, right: 20, bottom: 50, left: 70 }}
      />
    )

    // Should not render anything with only 1 data point
    expect(container.firstChild).toBeNull()
  })

  it('renders chart with multiple data points', () => {
    const { container } = renderWithTheme(
      <Voters
        firstVoteTimes={[1234567890, 1234567900, 1234567910]}
        size={500}
        margin={{ top: 20, right: 20, bottom: 50, left: 70 }}
      />
    )

    // Should render the chart
    expect(container.firstChild).not.toBeNull()
    expect(screen.getByText('Voters over time')).toBeInTheDocument()

    // Check for Victory chart elements
    const svg = container.querySelector('svg')
    expect(svg).toBeInTheDocument()
    expect(svg).toHaveAttribute('width', '500')
    expect(svg).toHaveAttribute('height', '500')
  })

  it('renders with correct heading and total', () => {
    renderWithTheme(
      <Voters
        firstVoteTimes={[1234567890, 1234567900]}
        size={500}
        margin={{ top: 20, right: 20, bottom: 50, left: 70 }}
      />
    )

    const heading = screen.getByRole('heading', { level: 2 })
    expect(heading).toHaveTextContent('Voters over time')
    expect(screen.getByText('2 voters, by time of first vote')).toBeInTheDocument()
  })

  it('keeps the two charts and their axis labels distinct on the same page', () => {
    const times = [Date.UTC(2025, 1, 1), Date.UTC(2025, 1, 2)]
    const { container } = renderWithTheme(
      <>
        <Voters firstVoteTimes={times} size={500} />
        <Commenters firstCommentTimes={times} size={500} />
      </>
    )
    expect(container.querySelectorAll('svg[role="img"]')).toHaveLength(2)
    const ids = Array.from(container.querySelectorAll('[id]'), (element) => element.id)
    expect(new Set(ids).size).toBe(ids.length)
  })

  it('draws the counts as steps', () => {
    const timestamps = [
      new Date('2023-01-01').getTime(),
      new Date('2023-01-02').getTime(),
      new Date('2023-01-03').getTime()
    ]

    const { container } = renderWithTheme(
      <Voters
        firstVoteTimes={timestamps}
        size={500}
        margin={{ top: 20, right: 20, bottom: 50, left: 70 }}
      />
    )

    // Victory renders path elements for the area chart
    const path = container.querySelector('path[role="presentation"]')
    expect(path).toBeInTheDocument()

    // Every segment of a step is either horizontal or vertical
    const corners = path
      .getAttribute('d')
      .match(/[\d.]+,[\d.]+/g)
      .map((corner) => corner.split(','))
    expect(corners.length).toBeGreaterThan(timestamps.length)
    corners.slice(1).forEach(([x, y], i) => {
      const [previousX, previousY] = corners[i]
      expect(x === previousX || y === previousY).toBe(true)
    })
  })

  it('lists the running total for each day, whatever order the times arrive in', () => {
    const { container } = renderWithTheme(
      <Voters
        firstVoteTimes={[
          new Date(2023, 0, 3, 9).getTime(),
          new Date(2023, 0, 1, 9).getTime(),
          new Date(2023, 0, 1, 17).getTime()
        ]}
        size={500}
      />
    )

    const totals = Array.from(container.querySelectorAll('tbody td'), (cell) => cell.textContent)
    expect(totals).toEqual(['2', '3'])
  })
})

describe('Commenters', () => {
  it('does not render with single data point', () => {
    const { container } = renderWithTheme(
      <Commenters firstCommentTimes={[1234567890]} size={500} />
    )
    expect(container.firstChild).toBeNull()
  })

  it('renders its own heading, total and daily counts', () => {
    renderWithTheme(<Commenters firstCommentTimes={[1234567890, 1234567900]} size={500} />)

    expect(screen.getByRole('heading', { level: 2 })).toHaveTextContent('Commenters over time')
    expect(screen.getByText('2 commenters, by time of first comment')).toBeInTheDocument()
    expect(screen.getByText('Commenters by day')).toBeInTheDocument()
  })
})

describe('cumulativePoints', () => {
  it('counts the first person as one and ends at the total', () => {
    expect(cumulativePoints([1000, 2000, 3000], 500)).toEqual([
      { x: new Date(1000), y: 1 },
      { x: new Date(2000), y: 2 },
      { x: new Date(3000), y: 3 }
    ])
  })

  it('reaches the total when every time is the same', () => {
    const points = cumulativePoints([1000, 1000, 1000], 500)
    expect(points[points.length - 1]).toEqual({ x: new Date(1000), y: 3 })
  })

  it('limits the points of a large conversation without changing any count', () => {
    const times = Array.from({ length: 50000 }, (_, i) => i * 1000)
    const points = cumulativePoints(times, 500)

    expect(points.length).toBeLessThanOrEqual(502)
    expect(points[0].y).toBe(1)
    expect(points[points.length - 1].y).toBe(50000)
    expect(points.every(({ x, y }) => x.getTime() === times[y - 1])).toBe(true)
  })
})

describe('dailyTotals', () => {
  it('starts a new day at local midnight', () => {
    const totals = dailyTotals([
      new Date(2023, 0, 1, 23, 59, 59).getTime(),
      new Date(2023, 0, 2).getTime(),
      new Date(2023, 0, 2, 12).getTime()
    ])

    expect(totals).toEqual([
      { day: new Date(2023, 0, 1).getTime(), total: 1 },
      { day: new Date(2023, 0, 2).getTime(), total: 3 }
    ])
  })
})
