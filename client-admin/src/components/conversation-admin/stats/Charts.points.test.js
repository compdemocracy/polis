// The two charts plot each time at its position in the list the server sent
// (y = index from 0, in the order received) with Victory's defaults, as on edge:
// the drawn path equals a chart built directly from that mapping.
import { render } from '@testing-library/react'
import { VictoryChart, VictoryArea } from 'victory'

import victoryTheme from './victoryTheme'
import theme from '../../../theme'
import Voters from './Voters'
import Commenters from './Commenters'

const reference = (times, size) => (
  <VictoryChart
    theme={victoryTheme}
    height={size}
    width={size}
    domainPadding={{ x: 0, y: [0, 20] }}
    scale={{ x: 'time' }}>
    <VictoryArea
      style={{ data: { fill: theme.colors.primary } }}
      data={times.map((d, i) => ({ x: new Date(d), y: i }))}
    />
  </VictoryChart>
)

const paths = (container) =>
  Array.from(container.querySelectorAll('path')).map((p) => p.getAttribute('d'))

// Out of order on purpose: edge plots them as received.
const times = [1700000200000, 1700000000000, 1700000100000, 1700000400000]

describe('Monitor charts', () => {
  it('Voters draws the same path as the index mapping', () => {
    const drawn = render(<Voters firstVoteTimes={times} size={400} />)
    const expected = render(reference(times, 400))
    expect(paths(drawn.container)).toEqual(paths(expected.container))
    expect(paths(drawn.container).length).toBeGreaterThan(0)
  })

  it('Commenters draws the same path as the index mapping', () => {
    const drawn = render(<Commenters firstCommentTimes={times.slice(0, 2)} size={350} />)
    const expected = render(reference(times.slice(0, 2), 350))
    expect(paths(drawn.container)).toEqual(paths(expected.container))
  })

  it('Commenters draws nothing for one time', () => {
    const { container } = render(<Commenters firstCommentTimes={[1]} size={350} />)
    expect(container.firstChild).toBeNull()
  })
})
